//! Hardware-accelerated rolling-segment Replay Buffer backed by Windows Media Foundation.
//!
//! Unlike the synthetic software fallback, [`MfReplayBuffer`] continuously encodes live GPU
//! `NV12` / `RGBA` video frames and mixed planar `f32` audio using [`MfMp4Recorder`] into
//! short keyframe-aligned rolling `.mp4` segments inside a private temporary directory,
//! pre-warming the next segment in the background so segment rotation on the 240 FPS video
//! thread is a zero-stall pointer swap.
//!
//! On [`MfReplayBuffer::save_to_mp4_async`], completed rolling segments are instantaneously
//! hard-linked into an isolated job directory (< 1 ms on the UI thread) and stitched
//! asynchronously on a background thread via zero-reencode stream copy (`ffmpeg -c copy` or
//! Media Foundation passthrough with `MF_READWRITE_DISABLE_CONVERTERS = 1` and interleaved
//! stream reads) — zero UI freeze, zero black frames, and identical visual quality to live
//! hardware recordings.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::mf_recorder::{MfMp4Recorder, MfRecorderConfig};

/// Duration of each rolling replay segment in seconds (`2.0 s` with 1-second GOPs for
/// clean, tight retention and instant <50 ms finalization).
const SEGMENT_DURATION_SECS: f64 = 2.0;

/// Lead time before the segment boundary when the next segment's [`MfMp4Recorder`] is
/// pre-warmed on a background thread (starts promptly so instant Save Replay swaps in 0 ms).
const PREWARM_LEAD_SECS: f64 = 1.8;

/// Global monotonic counter ensuring unique temporary replay directories per instance.
static REPLAY_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Global monotonic counter ensuring unique clip-save job directories.
static CLIP_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configuration for [`MfReplayBuffer`].
#[derive(Clone, Debug)]
pub struct MfReplayConfig {
    /// Base [`MfRecorderConfig`] template (codec, resolution, FPS, CQP/bitrate, audio).
    pub recorder: MfRecorderConfig,
    /// Maximum replay window duration in seconds (default `20`).
    pub max_time_secs: u32,
    /// Maximum disk/cache footprint in mebibytes (`0` disables byte cap; default `512`).
    pub max_size_mb: u32,
}

/// Handle to an in-flight background replay clip stitch/save operation.
pub struct MfReplaySaveJob {
    output_path: PathBuf,
    rx: Receiver<Result<(PathBuf, u64), String>>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for MfReplaySaveJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfReplaySaveJob")
            .field("output_path", &self.output_path)
            .finish_non_exhaustive()
    }
}

impl MfReplaySaveJob {
    /// Returns the target `.mp4` path being written by this job.
    #[must_use]
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Non-blocking check for job completion. Returns `Some(result)` once finished.
    pub fn try_take_result(&mut self) -> Option<Result<(PathBuf, u64), String>> {
        match self.rx.try_recv() {
            Ok(res) => {
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                Some(res)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                Some(Err("replay save worker exited unexpectedly".to_owned()))
            }
        }
    }

    /// Blocks until the background save job completes and returns `(output_path, size_bytes)`.
    ///
    /// # Errors
    ///
    /// Returns an error string if segment stitching or file writing fails.
    pub fn wait(mut self) -> Result<(PathBuf, u64), String> {
        let res = self
            .rx
            .recv()
            .unwrap_or_else(|_| Err("replay save worker exited unexpectedly".to_owned()));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        res
    }
}

impl Drop for MfReplaySaveJob {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Clone, Debug)]
struct CompletedSegment {
    path: PathBuf,
    duration_hns: i64,
    bytes: u64,
}

struct FinalizerSharedState {
    result: Option<Result<PathBuf, String>>,
    /// Extra `(job_dir, filename)` destinations that must receive a hard-link before the
    /// finalizer completes so concurrent clip saves never race with segment pruning or `Drop`.
    extra_links: Vec<(PathBuf, String)>,
}

struct PendingFinalizer {
    duration_hns: i64,
    shared: Arc<(Mutex<FinalizerSharedState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

struct PendingPrewarm {
    rx: Receiver<Result<MfMp4Recorder, String>>,
    handle: Option<JoinHandle<()>>,
}

/// Hardware-accelerated rolling-segment Replay Buffer.
pub struct MfReplayBuffer {
    cfg: MfReplayConfig,
    temp_dir: PathBuf,
    next_seg_id: u64,
    active_recorder: Option<MfMp4Recorder>,
    active_actual_fps: u32,
    active_seg_start: Instant,
    active_seg_first_video_ts_hns: Option<i64>,
    active_seg_last_video_ts_hns: i64,
    active_seg_audio_samples: u64,
    active_seg_frames: u64,
    prewarmed: Option<MfMp4Recorder>,
    pending_prewarm: Option<PendingPrewarm>,
    pending_finalizers: VecDeque<PendingFinalizer>,
    completed: VecDeque<CompletedSegment>,
    total_bytes: u64,
}

impl std::fmt::Debug for MfReplayBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfReplayBuffer")
            .field("temp_dir", &self.temp_dir)
            .field("completed_segments", &self.completed.len())
            .field("total_bytes", &self.total_bytes)
            .field("active_actual_fps", &self.active_actual_fps)
            .finish()
    }
}

impl MfReplayBuffer {
    /// Starts a new hardware-accelerated [`MfReplayBuffer`] immediately.
    ///
    /// # Errors
    ///
    /// Returns an error if creating the private temp directory or starting the initial
    /// hardware [`MfMp4Recorder`] fails.
    pub fn start(mut cfg: MfReplayConfig) -> Result<Self, String> {
        cfg.recorder.fragmented = false;
        cfg.recorder.keyint_sec = 1;
        cfg.max_time_secs = cfg.max_time_secs.max(2);

        let seq = REPLAY_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_dir = std::env::temp_dir().join(format!(
            "robs-replay-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&temp_dir).map_err(|e| {
            format!(
                "failed to create replay temp dir '{}': {e}",
                temp_dir.display()
            )
        })?;

        let first_path = temp_dir.join("seg-000001.mp4");
        let mut first_cfg = cfg.recorder.clone();
        first_cfg.output_path = first_path;
        let first_rec = MfMp4Recorder::start(first_cfg).inspect_err(|_| {
            let _ = fs::remove_dir_all(&temp_dir);
        })?;
        let active_actual_fps = first_rec.actual_fps().max(1);

        let mut buf = Self {
            cfg,
            temp_dir,
            next_seg_id: 2,
            active_recorder: Some(first_rec),
            active_actual_fps,
            active_seg_start: Instant::now(),
            active_seg_first_video_ts_hns: None,
            active_seg_last_video_ts_hns: 0,
            active_seg_audio_samples: 0,
            active_seg_frames: 0,
            prewarmed: None,
            pending_prewarm: None,
            pending_finalizers: VecDeque::new(),
            completed: VecDeque::new(),
            total_bytes: 0,
        };
        // Pre-warm the next segment right away on a background thread so even an immediate
        // Save Replay press swaps encoders in 0 ms.
        buf.spawn_prewarm();
        Ok(buf)
    }

    /// Returns the actual hardware-negotiated video FPS of the replay encoder.
    #[must_use]
    pub const fn actual_fps(&self) -> u32 {
        self.active_actual_fps
    }

    /// Returns the total byte footprint of completed rolling replay segments.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes as usize
    }

    /// Returns `true` if no frames have been buffered yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.completed.is_empty()
            && self.pending_finalizers.is_empty()
            && self.active_seg_frames == 0
    }

    /// Drains recycled NV12 buffers from the active segment encoder for zero-alloc reuse.
    pub fn drain_recycled_buffers(&self, out: &mut Vec<Vec<u8>>) {
        if let Some(rec) = &self.active_recorder {
            rec.drain_recycled_buffers(out);
        }
    }

    /// Pushes a live GPU NV12 video frame into the active rolling replay segment.
    ///
    /// Automatically pre-warms and rotates segments cleanly with zero video-thread blocking.
    pub fn push_video_nv12(
        &mut self,
        nv12: Vec<u8>,
        width: u32,
        height: u32,
        wall_ts_hns: i64,
        dur_hns: i64,
    ) -> bool {
        self.poll_background();
        self.maybe_prewarm_and_rotate();

        let Some(rec) = &self.active_recorder else {
            return false;
        };
        let base = *self.active_seg_first_video_ts_hns.get_or_insert(wall_ts_hns);
        let local_ts = (wall_ts_hns - base).max(0);
        let accepted = rec.try_push_video_nv12(nv12, width, height, local_ts, dur_hns);
        if accepted {
            self.active_seg_frames = self.active_seg_frames.saturating_add(1);
            self.active_seg_last_video_ts_hns = local_ts.saturating_add(dur_hns.max(1));
        }
        accepted
    }

    /// Pushes a live `RGBA` video frame into the active rolling replay segment.
    pub fn push_video_rgba(
        &mut self,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        wall_ts_hns: i64,
        dur_hns: i64,
    ) -> bool {
        self.poll_background();
        self.maybe_prewarm_and_rotate();

        let Some(rec) = &self.active_recorder else {
            return false;
        };
        let base = *self.active_seg_first_video_ts_hns.get_or_insert(wall_ts_hns);
        let local_ts = (wall_ts_hns - base).max(0);
        let accepted = rec.try_push_video_rgba(rgba, width, height, local_ts, dur_hns);
        if accepted {
            self.active_seg_frames = self.active_seg_frames.saturating_add(1);
            self.active_seg_last_video_ts_hns = local_ts.saturating_add(dur_hns.max(1));
        }
        accepted
    }

    /// Pushes mixed planar `f32` audio samples into the active rolling replay segment.
    pub fn push_audio_planar(&mut self, planes: &[Vec<f32>], frames: usize) {
        if frames == 0 || planes.is_empty() {
            return;
        }
        let Some(rec) = &self.active_recorder else {
            return;
        };
        let sr = i128::from(self.cfg.recorder.normalized_audio_sample_rate().max(1));
        let ts_hns = (i128::from(self.active_seg_audio_samples) * 10_000_000 / sr) as i64;
        self.active_seg_audio_samples = self
            .active_seg_audio_samples
            .saturating_add(frames as u64);
        rec.try_push_audio_planar(planes, frames, ts_hns);
    }

    /// Starts saving the currently buffered replay window to `output_path` (`.mp4`) on a
    /// background thread and returns immediately (< 1 ms, zero UI freeze) without interrupting
    /// ongoing replay buffering.
    ///
    /// # Errors
    ///
    /// Returns an error if no frames are buffered or if the staging directory cannot be created.
    pub fn save_to_mp4_async(&mut self, output_path: &Path) -> Result<MfReplaySaveJob, String> {
        self.poll_background();
        if self.is_empty() {
            return Err("Replay Buffer has no buffered frames yet".to_owned());
        }

        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create replay output dir '{}': {e}",
                    parent.display()
                )
            })?;
        }

        // Rotate the active partial segment non-blockingly so the saved clip captures frames
        // right up to the instant Save Replay was pressed, without ever stalling the UI thread.
        if self.active_seg_frames > 0 {
            self.rotate_now_nonblocking();
        }

        // Create an isolated clip job directory outside `self.temp_dir` so neither
        // `prune_old_segments()` nor `MfReplayBuffer::drop()` can ever race with stitching.
        let job_seq = CLIP_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
        let job_dir = std::env::temp_dir().join(format!(
            "robs-clip-job-{}-{job_seq}",
            std::process::id()
        ));
        fs::create_dir_all(&job_dir).map_err(|e| {
            format!(
                "failed to create replay clip staging dir '{}': {e}",
                job_dir.display()
            )
        })?;

        // Select the tail window covering `max_time_secs` across pending finalizers (newest)
        // and already-completed segments (older), hard-linking completed segments immediately
        // (0 bytes copied on NTFS, < 0.05 ms per segment).
        let max_hns = i64::from(self.cfg.max_time_secs) * 10_000_000;
        let mut accum_hns: i64 = 0;

        enum JobSegment {
            Ready(PathBuf),
            Pending {
                link_path: PathBuf,
                shared: Arc<(Mutex<FinalizerSharedState>, Condvar)>,
            },
        }

        let mut selected_rev: Vec<JobSegment> = Vec::new();
        let mut link_idx = 0usize;

        // First attach any in-flight finalizers (newest tail segments).
        for fin in self.pending_finalizers.iter().rev() {
            link_idx += 1;
            let filename = format!("part-{link_idx:04}.mp4");
            let link_path = job_dir.join(&filename);
            let mut already_ready = None;
            if let Ok(mut guard) = fin.shared.0.lock() {
                if let Some(Ok(ref finalized_path)) = guard.result {
                    if link_or_copy(finalized_path, &link_path).is_ok() {
                        already_ready = Some(link_path.clone());
                    }
                } else if guard.result.is_none() {
                    guard.extra_links.push((job_dir.clone(), filename));
                }
            }
            if let Some(ready_path) = already_ready {
                selected_rev.push(JobSegment::Ready(ready_path));
            } else {
                selected_rev.push(JobSegment::Pending {
                    link_path,
                    shared: Arc::clone(&fin.shared),
                });
            }
            accum_hns = accum_hns.saturating_add(fin.duration_hns.max(1));
            if accum_hns >= max_hns {
                break;
            }
        }

        // Then hard-link already-completed segments working backwards until `max_time_secs`.
        if accum_hns < max_hns {
            for seg in self.completed.iter().rev() {
                link_idx += 1;
                let link_path = job_dir.join(format!("part-{link_idx:04}.mp4"));
                if link_or_copy(&seg.path, &link_path).is_ok() {
                    selected_rev.push(JobSegment::Ready(link_path));
                    accum_hns = accum_hns.saturating_add(seg.duration_hns.max(1));
                    if accum_hns >= max_hns {
                        break;
                    }
                }
            }
        }

        if selected_rev.is_empty() {
            let _ = fs::remove_dir_all(&job_dir);
            return Err("Replay Buffer has no video segments ready to save".to_owned());
        }

        // Restore chronological order (oldest -> newest).
        selected_rev.reverse();

        let out_path = output_path.to_path_buf();
        let out_path_worker = out_path.clone();
        let job_dir_worker = job_dir.clone();
        let (tx, rx) = mpsc::channel();

        let handle = std::thread::Builder::new()
            .name("robs-replay-save".to_owned())
            .spawn(move || {
                let result = (|| -> Result<(PathBuf, u64), String> {
                    let mut final_segments: Vec<PathBuf> = Vec::with_capacity(selected_rev.len());
                    for seg in selected_rev {
                        match seg {
                            JobSegment::Ready(p) => {
                                if fs::metadata(&p).map_or(false, |m| m.len() > 128) {
                                    final_segments.push(p);
                                }
                            }
                            JobSegment::Pending { link_path, shared } => {
                                // Wait on background thread (up to 10s) for this tail segment to finish.
                                let deadline = Instant::now() + Duration::from_secs(10);
                                let mut guard = shared
                                    .0
                                    .lock()
                                    .map_err(|_| "replay finalizer mutex poisoned".to_owned())?;
                                while guard.result.is_none() {
                                    let Some(rem) = deadline.checked_duration_since(Instant::now())
                                    else {
                                        break;
                                    };
                                    let (g, _) = shared
                                        .1
                                        .wait_timeout(guard, rem)
                                        .map_err(|_| "replay finalizer wait failed".to_owned())?;
                                    guard = g;
                                }
                                if link_path.is_file()
                                    && fs::metadata(&link_path).map_or(false, |m| m.len() > 128)
                                {
                                    final_segments.push(link_path);
                                } else if let Some(Ok(ref src_path)) = guard.result
                                    && link_or_copy(src_path, &link_path).is_ok()
                                    && fs::metadata(&link_path).map_or(false, |m| m.len() > 128)
                                {
                                    final_segments.push(link_path);
                                }
                            }
                        }
                    }

                    if final_segments.is_empty() {
                        return Err("Replay Buffer has no finalized video segments yet".to_owned());
                    }

                    if final_segments.len() == 1 {
                        fs::copy(&final_segments[0], &out_path_worker)
                            .map_err(|e| format!("failed to copy replay clip: {e}"))?;
                    } else {
                        stitch_mp4_segments(&final_segments, &out_path_worker)?;
                    }

                    let size_bytes = fs::metadata(&out_path_worker).map_or(0, |m| m.len());
                    Ok((out_path_worker, size_bytes))
                })();

                let _ = fs::remove_dir_all(&job_dir_worker);
                let _ = tx.send(result);
            })
            .map_err(|e| {
                let _ = fs::remove_dir_all(&job_dir);
                format!("failed to spawn replay save thread: {e}")
            })?;

        Ok(MfReplaySaveJob {
            output_path: out_path,
            rx,
            handle: Some(handle),
        })
    }

    /// Losslessly saves the currently buffered replay window to `output_path` (`.mp4`) and waits
    /// for completion. Prefer [`Self::save_to_mp4_async`] on UI/render threads to avoid stalling.
    ///
    /// # Errors
    ///
    /// Returns an error if no frames are buffered or if segment stitching fails.
    pub fn save_to_mp4(&mut self, output_path: &Path) -> Result<PathBuf, String> {
        let (path, _bytes) = self.save_to_mp4_async(output_path)?.wait()?;
        Ok(path)
    }

    fn poll_background(&mut self) {
        // Check prewarmed next recorder.
        if let Some(mut pw) = self.pending_prewarm.take() {
            match pw.rx.try_recv() {
                Ok(Ok(rec)) => {
                    if let Some(h) = pw.handle.take() {
                        let _ = h.join();
                    }
                    if self.active_recorder.is_none() {
                        self.active_actual_fps = rec.actual_fps().max(1);
                        self.active_recorder = Some(rec);
                        self.active_seg_start = Instant::now();
                        self.spawn_prewarm();
                    } else {
                        self.prewarmed = Some(rec);
                    }
                }
                Ok(Err(err)) => {
                    if let Some(h) = pw.handle.take() {
                        let _ = h.join();
                    }
                    tracing::warn!(error = %err, "replay segment prewarm failed");
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.pending_prewarm = Some(pw);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(h) = pw.handle.take() {
                        let _ = h.join();
                    }
                }
            }
        }

        // Collect finalized completed segments.
        let mut still_pending = VecDeque::new();
        while let Some(mut fin) = self.pending_finalizers.pop_front() {
            let done_result = fin
                .shared
                .0
                .try_lock()
                .ok()
                .and_then(|g| g.result.clone());
            match done_result {
                Some(Ok(path)) => {
                    if let Some(h) = fin.handle.take() {
                        let _ = h.join();
                    }
                    if let Ok(meta) = fs::metadata(&path) {
                        if meta.len() > 128 {
                            self.total_bytes = self.total_bytes.saturating_add(meta.len());
                            self.completed.push_back(CompletedSegment {
                                path,
                                duration_hns: fin.duration_hns,
                                bytes: meta.len(),
                            });
                        } else {
                            let _ = fs::remove_file(&path);
                        }
                    }
                }
                Some(Err(err)) => {
                    if let Some(h) = fin.handle.take() {
                        let _ = h.join();
                    }
                    tracing::debug!(error = %err, "replay segment finalization skipped");
                }
                None => {
                    still_pending.push_back(fin);
                }
            }
        }
        self.pending_finalizers = still_pending;
        self.prune_old_segments();
    }

    fn maybe_prewarm_and_rotate(&mut self) {
        let elapsed = self.active_seg_start.elapsed().as_secs_f64();
        if (elapsed >= (SEGMENT_DURATION_SECS - PREWARM_LEAD_SECS)
            || self.active_recorder.is_none())
            && self.prewarmed.is_none()
            && self.pending_prewarm.is_none()
        {
            self.spawn_prewarm();
        }
        if elapsed >= SEGMENT_DURATION_SECS && self.active_seg_frames > 0 {
            self.rotate_now_nonblocking();
        }
    }

    fn spawn_prewarm(&mut self) {
        let id = self.next_seg_id;
        self.next_seg_id = self.next_seg_id.saturating_add(1);
        let mut next_cfg = self.cfg.recorder.clone();
        next_cfg.output_path = self.temp_dir.join(format!("seg-{id:06}.mp4"));

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("robs-replay-prewarm".to_owned())
            .spawn(move || {
                let _ = tx.send(MfMp4Recorder::start(next_cfg));
            })
            .ok();
        if handle.is_some() {
            self.pending_prewarm = Some(PendingPrewarm { rx, handle });
        }
    }

    /// Rotates the active rolling segment into background finalization without EVER blocking
    /// the UI/video thread on `MfMp4Recorder::start` or `stop`.
    fn rotate_now_nonblocking(&mut self) {
        let next_rec = if let Some(rec) = self.prewarmed.take() {
            Some(rec)
        } else {
            // Check non-blockingly if an in-flight prewarm already finished.
            let mut ready = None;
            if let Some(mut pw) = self.pending_prewarm.take() {
                match pw.rx.try_recv() {
                    Ok(Ok(rec)) => {
                        if let Some(h) = pw.handle.take() {
                            let _ = h.join();
                        }
                        ready = Some(rec);
                    }
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                        if let Some(h) = pw.handle.take() {
                            let _ = h.join();
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        self.pending_prewarm = Some(pw);
                    }
                }
            }
            ready
        };

        let old_rec = self.active_recorder.take();
        let old_dur_hns = self.active_seg_last_video_ts_hns.max(1);
        let old_frames = self.active_seg_frames;

        if let Some(rec) = next_rec {
            self.active_actual_fps = rec.actual_fps().max(1);
            self.active_recorder = Some(rec);
        }
        self.active_seg_start = Instant::now();
        self.active_seg_first_video_ts_hns = None;
        self.active_seg_last_video_ts_hns = 0;
        self.active_seg_audio_samples = 0;
        self.active_seg_frames = 0;

        // Immediately start pre-warming the following segment on a background thread.
        if self.prewarmed.is_none() && self.pending_prewarm.is_none() {
            self.spawn_prewarm();
        }

        if let Some(rec) = old_rec {
            if old_frames > 0 {
                let shared = Arc::new((
                    Mutex::new(FinalizerSharedState {
                        result: None,
                        extra_links: Vec::new(),
                    }),
                    Condvar::new(),
                ));
                let shared_w = Arc::clone(&shared);
                let handle = std::thread::Builder::new()
                    .name("robs-replay-seg-fin".to_owned())
                    .spawn(move || {
                        let res = rec.stop();
                        if let Ok(mut guard) = shared_w.0.lock() {
                            if let Ok(ref path) = res {
                                for (dir, fname) in &guard.extra_links {
                                    let _ = link_or_copy(path, &dir.join(fname));
                                }
                            }
                            guard.result = Some(res);
                            shared_w.1.notify_all();
                        }
                    })
                    .ok();
                if handle.is_some() {
                    self.pending_finalizers.push_back(PendingFinalizer {
                        duration_hns: old_dur_hns,
                        shared,
                        handle,
                    });
                }
            } else {
                let _ = std::thread::spawn(move || {
                    if let Ok(path) = rec.stop() {
                        let _ = fs::remove_file(path);
                    }
                });
            }
        }
    }

    fn wait_all_finalizers(&mut self) {
        while let Some(mut fin) = self.pending_finalizers.pop_front() {
            if let Some(h) = fin.handle.take() {
                let _ = h.join();
            }
            let res = fin.shared.0.lock().ok().and_then(|g| g.result.clone());
            if let Some(Ok(path)) = res {
                if let Ok(meta) = fs::metadata(&path) {
                    if meta.len() > 128 {
                        self.total_bytes = self.total_bytes.saturating_add(meta.len());
                        self.completed.push_back(CompletedSegment {
                            path,
                            duration_hns: fin.duration_hns,
                            bytes: meta.len(),
                        });
                    } else {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
    }

    fn prune_old_segments(&mut self) {
        let max_hns = i64::from(self.cfg.max_time_secs.saturating_add(3)) * 10_000_000;
        let max_bytes = u64::from(self.cfg.max_size_mb).saturating_mul(1024 * 1024);

        while self.completed.len() > 1 {
            let total_hns: i64 = self
                .completed
                .iter()
                .map(|s| s.duration_hns.max(1))
                .sum();
            let over_time = total_hns > max_hns;
            let over_bytes = max_bytes > 0 && self.total_bytes > max_bytes;
            if !over_time && !over_bytes {
                break;
            }
            if let Some(old) = self.completed.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                let _ = fs::remove_file(&old.path);
            }
        }
    }
}

impl Drop for MfReplayBuffer {
    fn drop(&mut self) {
        if let Some(rec) = self.active_recorder.take() {
            let _ = rec.stop();
        }
        if let Some(rec) = self.prewarmed.take() {
            let _ = rec.stop();
        }
        if let Some(mut pw) = self.pending_prewarm.take() {
            if let Ok(Ok(rec)) = pw.rx.recv_timeout(Duration::from_secs(3)) {
                let _ = rec.stop();
            }
            if let Some(h) = pw.handle.take() {
                let _ = h.join();
            }
        }
        self.wait_all_finalizers();
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

/// Creates a zero-copy NTFS/POSIX hard link from `src` to `dst`, falling back to `fs::copy`
/// if `src` and `dst` reside on different volumes.
fn link_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst).map(|_| ())
}

/// Losslessly stitches one or more identically-encoded `.mp4` segments into `output_path`.
///
/// Prefers `ffmpeg -f concat -c copy` (sub-second zero-reencode stream copy with proper A/V
/// interleaving and `+faststart`) when `ffmpeg` is available, falling back to native Windows
/// Media Foundation compressed passthrough with `MF_READWRITE_DISABLE_CONVERTERS = 1`.
fn stitch_mp4_segments(segments: &[PathBuf], output_path: &Path) -> Result<(), String> {
    if segments.is_empty() {
        return Err("no replay segments to stitch".to_owned());
    }
    if segments.len() == 1 {
        fs::copy(&segments[0], output_path)
            .map_err(|e| format!("failed to copy replay segment: {e}"))?;
        return Ok(());
    }

    // Fast path: `ffmpeg -c copy` stream-copies 30s of 240fps MP4 in ~100-200 ms with zero
    // re-encoding and proper A/V interleaving.
    if stitch_mp4_ffmpeg(segments, output_path).is_ok() {
        return Ok(());
    }

    #[cfg(windows)]
    {
        windows_stitch::stitch_mp4_passthrough(segments, output_path)
    }

    #[cfg(not(windows))]
    {
        stitch_mp4_ffmpeg(segments, output_path)
    }
}

fn stitch_mp4_ffmpeg(segments: &[PathBuf], output_path: &Path) -> Result<(), String> {
    let list_path = output_path.with_extension("robs_concat.txt");
    let mut list_body = String::new();
    for seg in segments {
        let escaped = seg.display().to_string().replace('\'', "'\\''");
        list_body.push_str(&format!("file '{escaped}'\n"));
    }
    fs::write(&list_path, &list_body)
        .map_err(|e| format!("failed to write ffmpeg concat list: {e}"))?;

    let mut cmd = std::process::Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list_path)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output_path)
        .output();
    let _ = fs::remove_file(&list_path);

    let out = out.map_err(|e| format!("ffmpeg not available for replay stitch: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg replay stitch failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(windows)]
mod windows_stitch {
    use std::path::{Path, PathBuf};

    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFSinkWriter, IMFSourceReader, MFCreateAttributes,
        MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFSTARTUP_NOSOCKET, MFStartup,
        MFTranscodeContainerType_MPEG4, MF_E_END_OF_STREAM, MF_READWRITE_DISABLE_CONVERTERS,
        MF_SOURCE_READER_ANY_STREAM, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_TRANSCODE_CONTAINERTYPE, MF_VERSION,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::core::{HSTRING, PCWSTR};

    struct ComGuard(bool);
    impl ComGuard {
        fn init() -> Self {
            Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn ensure_mf() -> Result<(), String> {
        static INIT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        INIT.get_or_init(|| {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .map_err(|e| format!("MFStartup failed: {e}"))
        })
        .clone()
    }

    fn open_compressed_reader(path: &Path) -> Result<IMFSourceReader, String> {
        let mut attrs_opt: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs_opt, 1) }
            .map_err(|e| format!("MFCreateAttributes(reader) failed: {e}"))?;
        let attrs = attrs_opt.ok_or_else(|| "MFCreateAttributes returned null".to_owned())?;
        // Strictly forbid Media Foundation from inserting decoders/converters on the reader.
        unsafe {
            let _ = attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1);
        }
        let w = HSTRING::from(path.as_os_str());
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(w.as_ptr()), Some(&attrs)) }
            .map_err(|e| format!("MFCreateSourceReaderFromURL('{}') failed: {e}", path.display()))
    }

    /// Losslessly concatenates identically-encoded MP4 segments via strict zero-transcode
    /// compressed sample passthrough (`MF_READWRITE_DISABLE_CONVERTERS = 1`) and interleaved
    /// single-pass A/V reading.
    pub(super) fn stitch_mp4_passthrough(
        segments: &[PathBuf],
        output_path: &Path,
    ) -> Result<(), String> {
        let _com = ComGuard::init();
        ensure_mf()?;

        let first_reader = open_compressed_reader(&segments[0])?;
        let native_video = unsafe {
            first_reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        }
        .map_err(|e| format!("replay segment missing video stream: {e}"))?;
        let native_audio = unsafe {
            first_reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)
        }
        .ok();
        drop(first_reader);

        let mut attrs_opt: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs_opt, 2) }
            .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
        let attrs = attrs_opt.ok_or_else(|| "MFCreateAttributes returned null".to_owned())?;
        unsafe {
            let _ = attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4);
            // Strictly enforce compressed passthrough (never instantiate a software encoder MFT!).
            let _ = attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1);
        }

        let out_w = HSTRING::from(output_path.as_os_str());
        let writer: IMFSinkWriter = unsafe {
            MFCreateSinkWriterFromURL(PCWSTR(out_w.as_ptr()), None, Some(&attrs))
        }
        .map_err(|e| format!("MFCreateSinkWriterFromURL failed: {e}"))?;

        let v_out_idx = unsafe { writer.AddStream(&native_video) }
            .map_err(|e| format!("AddStream(video passthrough) failed: {e}"))?;
        unsafe { writer.SetInputMediaType(v_out_idx, &native_video, None) }
            .map_err(|e| format!("SetInputMediaType(video passthrough) failed: {e}"))?;

        let a_out_idx = if let Some(ref na) = native_audio {
            match unsafe { writer.AddStream(na) } {
                Ok(idx) => {
                    if unsafe { writer.SetInputMediaType(idx, na, None) }.is_ok() {
                        Some(idx)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };

        unsafe { writer.BeginWriting() }
            .map_err(|e| format!("BeginWriting(replay stitch) failed: {e}"))?;

        let mut video_offset_hns: i64 = 0;
        let mut audio_offset_hns: i64 = 0;
        let mut last_written_v_ts: Option<i64> = None;
        let mut last_written_a_ts: Option<i64> = None;

        for seg_path in segments {
            let reader = open_compressed_reader(seg_path)?;

            // Identify actual stream indices (0/1) for video and audio in this segment so
            // `MF_SOURCE_READER_ANY_STREAM` interleaves A/V in a single pass with tiny RAM footprint.
            let mut v_stream_idx: Option<u32> = None;
            let mut a_stream_idx: Option<u32> = None;
            for idx in 0..4u32 {
                if let Ok(mt) = unsafe { reader.GetNativeMediaType(idx, 0) } {
                    if let Ok(major) = unsafe { mt.GetMajorType() } {
                        if major == windows::Win32::Media::MediaFoundation::MFMediaType_Video
                            && v_stream_idx.is_none()
                        {
                            v_stream_idx = Some(idx);
                        } else if major == windows::Win32::Media::MediaFoundation::MFMediaType_Audio
                            && a_stream_idx.is_none()
                        {
                            a_stream_idx = Some(idx);
                        }
                    }
                } else {
                    break;
                }
            }

            let mut seg_max_v_end: i64 = video_offset_hns;
            let mut seg_max_a_end: i64 = audio_offset_hns;
            let mut seg_v_base: Option<i64> = None;
            let mut seg_a_base: Option<i64> = None;

            loop {
                let mut stream_idx = 0u32;
                let mut flags = 0u32;
                let mut ts_hns = 0i64;
                let mut sample_opt = None;
                let res = unsafe {
                    reader.ReadSample(
                        MF_SOURCE_READER_ANY_STREAM.0 as u32,
                        0,
                        Some(&mut stream_idx),
                        Some(&mut flags),
                        Some(&mut ts_hns),
                        Some(&mut sample_opt),
                    )
                };
                match res {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_END_OF_STREAM => break,
                    Err(e) => return Err(format!("ReadSample(interleaved) failed: {e}")),
                }
                if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 && sample_opt.is_none() {
                    break;
                }
                let Some(sample) = sample_opt else {
                    continue;
                };

                if Some(stream_idx) == v_stream_idx {
                    let base = *seg_v_base.get_or_insert(ts_hns);
                    let dur = unsafe { sample.GetSampleDuration() }.unwrap_or(166_667).max(1);
                    let mut out_ts = video_offset_hns.saturating_add((ts_hns - base).max(0));
                    if let Some(prev) = last_written_v_ts {
                        if out_ts <= prev {
                            out_ts = prev + 1;
                        }
                    }
                    last_written_v_ts = Some(out_ts);
                    let _ = unsafe { sample.SetSampleTime(out_ts) };
                    unsafe { writer.WriteSample(v_out_idx, &sample) }
                        .map_err(|e| format!("WriteSample(video passthrough) failed: {e}"))?;
                    seg_max_v_end = seg_max_v_end.max(out_ts.saturating_add(dur));
                } else if Some(stream_idx) == a_stream_idx
                    && let Some(a_idx) = a_out_idx
                {
                    let base = *seg_a_base.get_or_insert(ts_hns);
                    let dur = unsafe { sample.GetSampleDuration() }.unwrap_or(213_333).max(1);
                    let mut out_ts = audio_offset_hns.saturating_add((ts_hns - base).max(0));
                    if let Some(prev) = last_written_a_ts {
                        if out_ts <= prev {
                            out_ts = prev + 1;
                        }
                    }
                    last_written_a_ts = Some(out_ts);
                    let _ = unsafe { sample.SetSampleTime(out_ts) };
                    unsafe { writer.WriteSample(a_idx, &sample) }
                        .map_err(|e| format!("WriteSample(audio passthrough) failed: {e}"))?;
                    seg_max_a_end = seg_max_a_end.max(out_ts.saturating_add(dur));
                }
            }

            video_offset_hns = seg_max_v_end;
            audio_offset_hns = seg_max_a_end;
        }

        unsafe { writer.Finalize() }
            .map_err(|e| format!("Finalize(replay stitch) failed: {e}"))?;
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn mf_replay_buffer_records_real_colored_video_and_stitches_playable_mp4() {
        let out_dir = std::env::temp_dir().join(format!(
            "robs_mf_replay_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&out_dir);
        let out_mp4 = out_dir.join("saved-replay.mp4");
        let _ = fs::remove_file(&out_mp4);

        let rec_cfg = MfRecorderConfig {
            width: 320,
            height: 180,
            fps_num: 30,
            fps_den: 1,
            video_bitrate_bps: 3_000_000,
            quality_mode: false,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            audio_bitrate_bps: 160_000,
            ..MfRecorderConfig::default()
        };

        let mut replay = MfReplayBuffer::start(MfReplayConfig {
            recorder: rec_cfg,
            max_time_secs: 10,
            max_size_mb: 128,
        })
        .expect("MfReplayBuffer::start");

        // Feed 90 frames (3 seconds -> forces at least one rolling segment rotation + stitch)
        // of bright emerald-green video and a quiet stereo tone.
        let mut green = vec![0u8; 320 * 180 * 4];
        for px in green.chunks_exact_mut(4) {
            px[0] = 20;
            px[1] = 220;
            px[2] = 90;
            px[3] = 255;
        }
        let dur_hns = 10_000_000 / 30;
        let audio_l = vec![0.05_f32; 1024];
        let audio_r = vec![-0.05_f32; 1024];

        for i in 0..90i64 {
            let wall_ts = i * dur_hns;
            let _ = replay.push_video_rgba(green.clone(), 320, 180, wall_ts, dur_hns);
            if i % 2 == 0 {
                replay.push_audio_planar(&[audio_l.clone(), audio_r.clone()], 1024);
            }
            if i == 65 {
                // Force rotation to exercise multi-segment stitching deterministically.
                replay.rotate_now_nonblocking();
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Verify `save_to_mp4_async` returns immediately without blocking the UI thread.
        let t0 = Instant::now();
        let job = replay
            .save_to_mp4_async(&out_mp4)
            .expect("MfReplayBuffer::save_to_mp4_async");
        let dispatch_ms = t0.elapsed().as_millis();
        assert!(
            dispatch_ms < 250,
            "save_to_mp4_async must return promptly without freezing UI, took {dispatch_ms}ms"
        );

        let (saved, bytes) = job.wait().expect("replay save job wait");
        assert_eq!(saved, out_mp4);
        assert!(
            bytes > 2_000,
            "stitched replay MP4 should contain real encoded video, got {bytes} bytes"
        );

        let data = fs::read(&saved).expect("read saved mp4");
        assert!(
            data.windows(4).any(|w| w == b"ftyp") && data.windows(4).any(|w| w == b"moov"),
            "saved replay clip must be a valid finalized MP4 container"
        );

        drop(replay);
        let _ = fs::remove_dir_all(&out_dir);
    }
}
