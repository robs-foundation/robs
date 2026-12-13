//! Live [`StudioRuntime`] bridge connecting `robs-core`, `robs-gpu`, `robs-audio`,
//! `robs-sources`, `robs-capture`, `robs-media`, `robs-websocket`, and `robs-migrate`
//! into a unified desktop runtime loop for `robs-app`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use glam::Vec2;
use parking_lot::{Condvar, Mutex, RwLock};
use robs_audio::filters::{
    CompressorConfig, CompressorFilter, DetectorMode, ExpanderConfig, ExpanderFilter, GainConfig,
    GainFilter, InvertPolarityFilter, LimiterConfig, LimiterFilter, NoiseGateConfig,
    NoiseGateFilter, SpectralNoiseSuppressConfig, SpectralNoiseSuppressFilter, ThreeBandEqConfig,
    ThreeBandEqFilter, UpwardCompressorConfig, UpwardCompressorFilter,
};
use robs_audio::{
    AUDIO_FRAME_SIZE, AudioFilter, AudioFrame, AudioMixer, MixedAudioTick, SourceMixerConfig,
    VolmeterSnapshot,
};
use robs_capture::{
    AudioCaptureConfig, AudioCaptureSession, AudioCaptureTarget, CameraCaptureConfig,
    CaptureBackend, CaptureKind, CapturePixelFormat, CaptureResult, CaptureTarget,
    CaptureTargetId, CapturedAudioChunk, DisplayCaptureConfig, VideoCaptureSession,
    WindowCaptureConfig, WindowMatchPriority, default_platform_backend,
};
use robs_core::{
    BoundsType, EngineEvent, FilterRecord, FontDesc, FrameStatsTracker, GlobalConfig, OutputMode,
    ProfileConfig, SceneCollection, SceneId, SceneItem, SceneItemId, Settings, SourceAudioSettings,
    SourceCaps, SourceId, SourceKind, SourceRecord, StudioEngine, Transform2D, load_json,
    load_toml, save_toml_atomic,
};
use robs_gpu::{
    FrameBlendShape, GpuContext, MAX_SUBFRAMES_PER_TICK, SceneCompositor, parse_frame_blend_filter,
};
use robs_media::{
    AudioCodec, AudioEncoder, AudioEncoderConfig, BYTES_PER_TARGET_MB, ClipCompressionConfig,
    ClipCompressorJob, ClipFpsCap, ClipResolutionCap, EncoderPacket, FfmpegH264Encoder,
    HybridMp4Config, HybridMp4Muxer, MfMp4Recorder, MfRecorderConfig, MfReplayBuffer,
    MfReplayConfig, MfReplaySaveJob, MjpegVideoEncoder, MonotonicTimer, Mp4AudioTrackConfig, Mp4Flavor,
    Mp4VideoTrackConfig, NalPriority, PacketKind, PcmS16AudioEncoder, RecordingSession,
    ReplayBuffer, ReplayBufferConfig, ServiceRegistry, SyntheticH264Encoder, VideoCodec,
    VideoEncoder, VideoEncoderConfig, default_compressed_clip_path, format_obs_filename,
};
use robs_migrate::{
    MigrationOptions, MigrationReport, ObsMigrator, default_robs_config_dir,
};
use robs_sources::{SourceRegistry, SourceRuntime};
use robs_websocket::{
    McpRuntimeCommand, McpServerConfig, McpServerHandle, WebSocketServerHandle, WsServerConfig,
    start_mcp_server, start_server,
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, get_current_pid};
use tracing::{debug, info, warn};

use crate::state::{AutoSceneSwitcherState, UiState};

/// Seconds between the Mac/ISO MP4 epoch (1904-01-01) and the Unix epoch (1970-01-01).
const MAC_TO_UNIX_EPOCH_SECS: u64 = 2_082_844_800;

/// Interval between system CPU/RAM telemetry refreshes.
const SYSINFO_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Maximum fallback wait between background video capture polls when a session is idle
/// (event-driven WGC `FrameArrived` wakes immediately in < 0.05 ms when frames arrive).
const CAPTURE_WAIT_IDLE_INTERVAL: Duration = Duration::from_millis(4);

/// Maximum number of 1024-sample audio mix quanta executed in a single UI frame.
const MAX_AUDIO_QUANTA_PER_FRAME: usize = 4;

/// A captured video frame ready for direct GPU upload (preserving native `Bgra8` without CPU swizzle).
struct CapturedFrameBuffer {
    width: u32,
    height: u32,
    is_bgra: bool,
    data: Vec<u8>,
}

/// Background capture worker wrapping a [`VideoCaptureSession`] so OS frame acquisition
/// never blocks the UI or compositor thread.
///
/// Newly created workers start **parked** (`active = false`) on a [`Condvar`], consuming
/// zero CPU and issuing zero OS capture / DWM calls until activated via [`Self::set_active`].
/// Uses a multi-slot recycled frame buffer pool and event-driven `FrameArrived` wakeups to
/// sustain 240+ FPS capture with zero per-frame 8 MB heap/VM allocations and zero CPU BGRA->RGBA swizzle.
struct AsyncVideoCapture {
    latest_frame: Arc<Mutex<Option<CapturedFrameBuffer>>>,
    blend_queue: Arc<Mutex<VecDeque<CapturedFrameBuffer>>>,
    blend_fps: Arc<std::sync::atomic::AtomicU32>,
    recycle_pool: Arc<Mutex<Vec<Vec<u8>>>>,
    active: Arc<(Mutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AsyncVideoCapture {
    /// Spawns a background thread (`"robs-capture-worker"`) owning `session`, paced cleanly to
    /// `target_period_ns` (or faster when per-source Frame Blending is active).
    fn new(mut session: Box<dyn VideoCaptureSession>, target_period_ns: Arc<AtomicU64>) -> Self {
        let latest_frame = Arc::new(Mutex::new(None));
        let blend_queue = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_SUBFRAMES_PER_TICK)));
        let blend_fps = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let recycle_pool: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::with_capacity(16)));
        let active = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let latest_clone = Arc::clone(&latest_frame);
        let queue_clone = Arc::clone(&blend_queue);
        let blend_fps_clone = Arc::clone(&blend_fps);
        let recycle_clone = Arc::clone(&recycle_pool);
        let active_clone = Arc::clone(&active);
        let period_clone = target_period_ns;
        let stop_clone = Arc::clone(&stop);

        let worker = thread::Builder::new()
            .name("robs-capture-worker".to_owned())
            .spawn(move || {
                let mut last_grab = Instant::now() - Duration::from_secs(1);
                let mut reuse_buf: Vec<u8> = Vec::new();

                while !stop_clone.load(Ordering::SeqCst) {
                    {
                        let mut active_guard = active_clone.0.lock();
                        while !*active_guard && !stop_clone.load(Ordering::SeqCst) {
                            active_clone.1.wait(&mut active_guard);
                        }
                    }
                    if stop_clone.load(Ordering::SeqCst) {
                        break;
                    }

                    // Pace capture cleanly across ALL target FPS (including 144/240/480 FPS when
                    // Frame Blending is active) without wasting GB/s on unconsumed frames.
                    let global_period_ns =
                        period_clone.load(Ordering::Relaxed).clamp(2_000_000, 250_000_000);
                    let target_blend_fps = blend_fps_clone.load(Ordering::Relaxed);
                    let period_ns = if target_blend_fps > 0 {
                        let blend_period = (1_000_000_000u64 / u64::from(target_blend_fps))
                            .clamp(1_500_000, 250_000_000);
                        global_period_ns.min(blend_period)
                    } else {
                        global_period_ns
                    };
                    let min_gap = Duration::from_nanos((period_ns * 80) / 100);
                    let elapsed = last_grab.elapsed();
                    if elapsed < min_gap {
                        let rem = (min_gap - elapsed).min(Duration::from_millis(8));
                        if rem >= Duration::from_millis(1) {
                            thread::sleep(rem);
                            if stop_clone.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                    }

                    if reuse_buf.capacity() == 0 {
                        if let Some(buf) = recycle_clone.lock().pop() {
                            reuse_buf = buf;
                        }
                    }

                    let mut got_frame = false;
                    match session.try_next_frame_with_buf(&mut reuse_buf) {
                        Ok(Some(captured)) if captured.width > 0 && captured.height > 0 => {
                            last_grab = Instant::now();
                            let (width, height) = (captured.width, captured.height);
                            let expected = (width as usize)
                                .saturating_mul(height as usize)
                                .saturating_mul(4);
                            let (is_bgra, data) = match captured.format {
                                CapturePixelFormat::Bgra8 => (true, captured.data),
                                CapturePixelFormat::Rgba8 => (false, captured.data),
                                _ => (false, captured.into_premultiplied_rgba8()),
                            };
                            if data.len() == expected {
                                got_frame = true;
                                let frame = CapturedFrameBuffer {
                                    width,
                                    height,
                                    is_bgra,
                                    data,
                                };
                                if target_blend_fps > 0 {
                                    let evicted = {
                                        let mut q = queue_clone.lock();
                                        let old = if q.len() >= MAX_SUBFRAMES_PER_TICK {
                                            q.pop_front()
                                        } else {
                                            None
                                        };
                                        q.push_back(frame);
                                        old
                                    };
                                    if let Some(old) = evicted {
                                        let mut pool = recycle_clone.lock();
                                        if pool.len() < 16 {
                                            pool.push(old.data);
                                        }
                                    }
                                } else {
                                    let prev = {
                                        let mut slot = latest_clone.lock();
                                        slot.replace(frame)
                                    };
                                    if let Some(old) = prev {
                                        let mut pool = recycle_clone.lock();
                                        if pool.len() < 4 {
                                            pool.push(old.data);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }

                    if !stop_clone.load(Ordering::SeqCst) && !got_frame {
                        let wait_dur = if target_blend_fps > 0 {
                            Duration::from_millis(2)
                        } else {
                            CAPTURE_WAIT_IDLE_INTERVAL
                        };
                        let _ = session.wait_for_frame(wait_dur);
                    }
                }
            });

        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to spawn robs-capture-worker thread");
                None
            }
        };

        Self {
            latest_frame,
            blend_queue,
            blend_fps,
            recycle_pool,
            active,
            stop,
            worker,
        }
    }

    /// Configures per-source Frame Blending sub-frame capture rate (`0` disables blending).
    fn set_blend_fps(&self, fps: u32) {
        let prev = self.blend_fps.swap(fps, Ordering::Relaxed);
        if prev > 0 && fps == 0 {
            if let Some(mut q) = self.blend_queue.try_lock() {
                let mut pool = self.recycle_pool.lock();
                for old in q.drain(..) {
                    if pool.len() < 4 {
                        pool.push(old.data);
                    }
                }
            }
        }
    }

    /// Activates or parks the background capture worker, notifying the [`Condvar`] only
    /// on state transitions so steady-state per-frame updates avoid unnecessary wakeups.
    fn set_active(&self, active: bool) {
        let mut guard = self.active.0.lock();
        if *guard != active {
            *guard = active;
            self.active.1.notify_all();
        }
    }

    /// Non-blocking take of the newest captured frame buffer (`BGRA8` or `RGBA8`).
    ///
    /// Uses `try_lock()` so the compositor/UI thread never blocks waiting for the capture worker.
    fn try_take_frame(&self) -> Option<CapturedFrameBuffer> {
        self.latest_frame.try_lock()?.take()
    }

    /// Non-blocking drain of all queued high-FPS sub-frames for Frame Blending.
    fn try_drain_frames(&self, out: &mut Vec<CapturedFrameBuffer>) {
        if let Some(mut q) = self.blend_queue.try_lock() {
            out.extend(q.drain(..));
        }
    }

    /// Returns a consumed frame's pixel buffer back to the capture worker for zero-alloc reuse.
    fn recycle_buffer(&self, buf: Vec<u8>) {
        let cap = if self.blend_fps.load(Ordering::Relaxed) > 0 {
            16
        } else {
            4
        };
        if let Some(mut pool) = self.recycle_pool.try_lock() {
            if pool.len() < cap {
                pool.push(buf);
            }
        }
    }
}

impl Drop for AsyncVideoCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let _guard = self.active.0.lock();
            self.active.1.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Lightweight background monitor polling process CPU usage (%) and resident memory (MiB)
/// via `sysinfo` every [`SYSINFO_POLL_INTERVAL`] without stalling the UI thread.
struct AsyncSysinfoMonitor {
    metrics: Arc<Mutex<(f32, f64)>>,
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl AsyncSysinfoMonitor {
    /// Spawns the `"robs-sysinfo-worker"` background thread.
    fn spawn() -> Self {
        let metrics = Arc::new(Mutex::new((0.0_f32, 0.0_f64)));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));

        let metrics_clone = Arc::clone(&metrics);
        let stop_clone = Arc::clone(&stop);
        let wake_clone = Arc::clone(&wake);

        let worker = thread::Builder::new()
            .name("robs-sysinfo-worker".to_owned())
            .spawn(move || {
                let mut sys = System::new();
                while !stop_clone.load(Ordering::SeqCst) {
                    let sample = poll_system_metrics(&mut sys);
                    *metrics_clone.lock() = sample;

                    let mut guard = wake_clone.0.lock();
                    if stop_clone.load(Ordering::SeqCst) {
                        break;
                    }
                    let _ = wake_clone.1.wait_for(&mut guard, SYSINFO_POLL_INTERVAL);
                }
            });

        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to spawn robs-sysinfo-worker thread");
                None
            }
        };

        Self {
            metrics,
            stop,
            wake,
            worker,
        }
    }

    /// Non-blocking read of the latest `(cpu_usage_percent, memory_usage_mb)` sample.
    fn try_read(&self) -> Option<(f32, f64)> {
        self.metrics.try_lock().map(|guard| *guard)
    }

    /// Signals the background worker to wake and exit cleanly, joining its thread.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let _guard = self.wake.0.lock();
            self.wake.1.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AsyncSysinfoMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Active video encoder backend used for local recording and the replay buffer.
enum ActiveVideoEncoder {
    /// Real cross-platform H.264 encoder powered by `ffmpeg` (`libx264`).
    FfmpegH264(FfmpegH264Encoder),
    /// Fast pure-Rust synthetic H.264 fallback when `ffmpeg` / `libx264` is unavailable.
    SyntheticH264(SyntheticH264Encoder),
    /// Real RGBA-to-JPEG Motion JPEG encoder.
    Mjpeg(MjpegVideoEncoder),
}

impl ActiveVideoEncoder {
    fn codec(&self) -> VideoCodec {
        match self {
            Self::FfmpegH264(enc) => enc.codec(),
            Self::SyntheticH264(enc) => enc.codec(),
            Self::Mjpeg(enc) => enc.codec(),
        }
    }

    fn config(&self) -> &VideoEncoderConfig {
        match self {
            Self::FfmpegH264(enc) => enc.config(),
            Self::SyntheticH264(enc) => enc.config(),
            Self::Mjpeg(enc) => enc.config(),
        }
    }

    fn mp4_extra_data(&self) -> Vec<u8> {
        match self {
            Self::FfmpegH264(enc) => enc.avcc_extradata(),
            Self::SyntheticH264(enc) => enc.avcc_extradata(),
            Self::Mjpeg(_) => Vec::new(),
        }
    }

    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        pts: i64,
        timestamp_usec: i64,
    ) -> robs_media::MediaResult<Vec<robs_media::EncoderPacket>> {
        match self {
            Self::FfmpegH264(enc) => enc.encode_rgba(rgba, pts, timestamp_usec),
            Self::SyntheticH264(enc) => enc.encode_rgba(rgba, pts, timestamp_usec),
            Self::Mjpeg(enc) => enc.encode_rgba(rgba, pts, timestamp_usec),
        }
    }

    fn flush(&mut self) -> robs_media::MediaResult<Vec<robs_media::EncoderPacket>> {
        match self {
            Self::FfmpegH264(enc) => enc.flush(),
            Self::SyntheticH264(enc) => enc.flush(),
            Self::Mjpeg(enc) => enc.flush(),
        }
    }
}

/// Snapshot of live playback and slide transport state for a media or slideshow source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaTransportStatus {
    /// Whether playback or slideshow auto-advance is currently running.
    pub is_playing: bool,
    /// Current playback cursor position in milliseconds (`0` if unavailable).
    pub cursor_ms: u64,
    /// Total media duration in milliseconds (`0` if unavailable or unknown).
    pub duration_ms: u64,
    /// `(current_slide_index, total_slides)` when the source is a slideshow.
    pub slide_status: Option<(usize, usize)>,
}

/// Tracks an in-flight background Media Foundation MP4 finalization so stopping a
/// recording never blocks the UI or compositor mutex while NVENC flushes and writes `moov`.
struct FinalizingRecording {
    output_path: PathBuf,
    frames_encoded: u64,
    done_rx: std::sync::mpsc::Receiver<Result<(PathBuf, u64), String>>,
    worker: Option<JoinHandle<()>>,
}

/// Tracks an in-flight background Replay Buffer clip stitch/save so clipping never freezes
/// the UI, preview, or capture threads.
struct SavingReplayClip {
    output_path: PathBuf,
    auto_compress: bool,
    target_mb: u32,
    job: MfReplaySaveJob,
}

/// Live Studio runtime coordinating the engine, GPU compositor, audio mixer,
/// capture sessions, encoders, Hybrid MP4 recorder, replay buffer, telemetry,
/// persistence, OBS migration, and embedded WebSocket v5 server.
pub struct StudioRuntime {
    /// Thread-safe core Studio engine shared with the UI and embedded WebSocket server.
    pub engine: Arc<RwLock<StudioEngine>>,
    /// Six-track planar `f32` audio mixer and per-source volmeters.
    pub audio_mixer: AudioMixer,
    /// Instantiated clean-room source runtimes keyed by [`SourceId`].
    pub source_runtimes: HashMap<SourceId, Box<dyn SourceRuntime>>,
    /// Offscreen `wgpu` scene compositor once GPU initialization has completed.
    pub compositor: Option<SceneCompositor>,
    /// `egui` texture ID bound to the compositor's Preview render target.
    pub preview_tex_id: Option<egui::TextureId>,
    /// `egui` texture ID bound to the compositor's Program render target.
    pub program_tex_id: Option<egui::TextureId>,
    /// Current pixel dimensions `(width, height)` of the Preview render target.
    pub preview_size: (u32, u32),
    /// Current pixel dimensions `(width, height)` of the Program render target.
    pub program_size: (u32, u32),
    /// Active ROBS configuration root directory for `global.toml`, `profiles/`, and `scenes/`.
    pub config_dir: PathBuf,
    /// Whether the embedded OBS WebSocket v5 server is currently listening.
    pub websocket_running: bool,
    /// Bound socket address string of the running WebSocket server, if active.
    pub websocket_addr: Option<String>,
    /// Whether the embedded MCP (Model Context Protocol) HTTP server for AI editing is listening.
    pub mcp_running: bool,
    /// Bound socket address string of the running MCP HTTP server, if active.
    pub mcp_addr: Option<String>,
    /// Active 256-bit Bearer authentication token for the embedded MCP HTTP server, if running.
    pub mcp_token: Option<String>,
    /// Current memory footprint of packets cached in the replay buffer, in bytes.
    pub replay_buffer_bytes: usize,
    /// Report from automatic first-run or manual OBS Studio migration, if any.
    pub auto_migrated_report: Option<MigrationReport>,

    capture_backend: Box<dyn CaptureBackend>,
    capture_target_period_ns: Arc<AtomicU64>,
    preview_hidden: bool,
    video_frame_gen: u64,
    last_compositor_render: Instant,
    video_captures: HashMap<SourceId, AsyncVideoCapture>,
    video_capture_gen: HashMap<SourceId, u64>,
    video_capture_attempted: HashSet<SourceId>,
    audio_captures: HashMap<SourceId, Box<dyn AudioCaptureSession>>,
    source_showing: HashMap<SourceId, bool>,
    mixed_audio_scratch: Option<MixedAudioTick>,
    capture_chunks_scratch: Vec<CapturedAudioChunk>,
    dim_updates_scratch: Vec<(SourceId, u32, u32)>,
    recording_session: Option<RecordingSession>,
    mf_recorder: Option<MfMp4Recorder>,
    mf_output_path: Option<PathBuf>,
    mf_finalizers: Vec<FinalizingRecording>,
    replay_savers: Vec<SavingReplayClip>,
    auto_compress_jobs: Vec<ClipCompressorJob>,
    finalized_status_queue: Vec<String>,
    mf_video_fps: u32,
    mf_video_frame_idx: u64,
    mf_video_accum_sec: f64,
    mf_audio_sample_idx: u64,
    mf_nv12_pool: Vec<Vec<u8>>,
    mf_replay: Option<MfReplayBuffer>,
    mf_replay_timer: MonotonicTimer,
    mf_replay_video_fps: u32,
    mf_replay_frame_idx: u64,
    mf_replay_accum_sec: f64,
    mf_replay_audio_sample_idx: u64,
    video_encoder: Option<ActiveVideoEncoder>,
    audio_encoder: Option<PcmS16AudioEncoder>,
    encode_rgba_scratch: Vec<u8>,
    video_frame_pts: i64,
    audio_sample_pts: i64,
    audio_tick_accum_sec: f64,
    replay_buffer: ReplayBuffer,
    streaming_timer: MonotonicTimer,
    recording_timer: MonotonicTimer,
    frame_stats: FrameStatsTracker,
    sysinfo_monitor: AsyncSysinfoMonitor,
    elapsed_sec: f32,
    tokio_rt: tokio::runtime::Runtime,
    ws_handle: Option<WebSocketServerHandle>,
    mcp_handle: Option<McpServerHandle>,
}

impl Default for StudioRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl StudioRuntime {
    /// Creates a [`StudioRuntime`] using the platform default ROBS configuration directory.
    ///
    /// On first launch (when `<config_dir>/global.toml` does not yet exist), automatically
    /// attempts a non-destructive legacy OBS Studio migration via
    /// [`ObsMigrator::auto_migrate_if_needed`]. If no saved collection exists, seeds a crisp
    /// starter scene with an animated SMPTE `TestPatternSource` (including stereo test tone)
    /// and a `"ROBS Studio"` `TextSource` so video and audio meters are immediately live.
    #[must_use]
    pub fn new() -> Self {
        let dir = default_robs_config_dir();
        let auto_report = match ObsMigrator::auto_migrate_if_needed(&dir) {
            Ok(report) => report,
            Err(err) => {
                warn!(error = %err, "automatic OBS migration skipped due to error");
                None
            }
        };

        let fresh_global =
            !dir.join("global.toml").is_file() && !dir.join("global.toml.bak").is_file();
        let mut runtime = Self::new_with_config_dir(dir);
        if fresh_global {
            let detected = robs_core::detect_system_language();
            runtime.engine.write().global.language = detected.code().to_owned();
        }
        runtime.auto_migrated_report = auto_report;

        // Only auto-start the embedded WebSocket server when explicitly enabled AND protected
        // by SHA-256 authentication with a non-empty password.
        let (ws_enabled, ws_authed) = {
            let eng = runtime.engine.read();
            let ws = &eng.profile.websocket;
            (ws.enabled, ws.auth_enabled && !ws.password.trim().is_empty())
        };
        if ws_enabled && ws_authed {
            if let Err(err) = runtime.toggle_websocket_server() {
                warn!(error = %err, "failed to autostart embedded WebSocket server");
            }
        } else if ws_enabled {
            warn!(
                "skipped embedded WebSocket server autostart because authentication or password is not configured"
            );
        }

        // Security: NEVER auto-start the embedded MCP HTTP server on launch. Users must
        // explicitly enable it via Tools -> Start MCP Server (AI Control), which requires a
        // freshly generated 256-bit Bearer token.

        runtime
    }

    /// Creates a [`StudioRuntime`] rooted at an explicit configuration directory `dir`.
    ///
    /// Loads existing `global.toml`, active profile, and active scene collection when present,
    /// or initializes a default engine seeded with a live starter scene (`SMPTE Test Pattern`
    /// + `"ROBS Studio"` text overlay).
    #[must_use]
    pub fn new_with_config_dir(dir: PathBuf) -> Self {
        let mut engine = StudioEngine::new_default();
        let loaded_collection = load_persisted_engine_state(&dir, &mut engine);

        if !loaded_collection {
            seed_starter_scene(&mut engine);
        }

        let priority = engine.global.process_priority;
        apply_os_process_priority(priority);

        let audio_info = engine.profile.audio;
        let base_size = (
            engine.profile.video.base_width.max(1),
            engine.profile.video.base_height.max(1),
        );
        let replay_cfg = ReplayBufferConfig {
            max_time_secs: engine.profile.simple_output.replay_buffer_secs,
            max_size_mb: engine.profile.simple_output.replay_buffer_max_mb,
        };

        let tokio_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .or_else(|_| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
            })
            .expect("failed to initialize Tokio runtime for StudioRuntime");

        let mut runtime = Self {
            engine: Arc::new(RwLock::new(engine)),
            audio_mixer: AudioMixer::new(audio_info),
            source_runtimes: HashMap::new(),
            compositor: None,
            preview_tex_id: None,
            program_tex_id: None,
            preview_size: base_size,
            program_size: base_size,
            config_dir: dir,
            websocket_running: false,
            websocket_addr: None,
            mcp_running: false,
            mcp_addr: None,
            mcp_token: None,
            replay_buffer_bytes: 0,
            auto_migrated_report: None,
            capture_backend: default_platform_backend(),
            capture_target_period_ns: Arc::new(AtomicU64::new(16_666_667)),
            preview_hidden: false,
            video_frame_gen: 0,
            last_compositor_render: Instant::now() - Duration::from_secs(1),
            video_captures: HashMap::new(),
            video_capture_gen: HashMap::new(),
            video_capture_attempted: HashSet::new(),
            audio_captures: HashMap::new(),
            source_showing: HashMap::new(),
            mixed_audio_scratch: None,
            capture_chunks_scratch: Vec::with_capacity(8),
            dim_updates_scratch: Vec::with_capacity(8),
            recording_session: None,
            mf_recorder: None,
            mf_output_path: None,
            mf_finalizers: Vec::new(),
            replay_savers: Vec::new(),
            auto_compress_jobs: Vec::new(),
            finalized_status_queue: Vec::new(),
            mf_video_fps: 60,
            mf_video_frame_idx: 0,
            mf_video_accum_sec: 0.0,
            mf_audio_sample_idx: 0,
            mf_nv12_pool: Vec::with_capacity(24),
            mf_replay: None,
            mf_replay_timer: MonotonicTimer::new(),
            mf_replay_video_fps: 60,
            mf_replay_frame_idx: 0,
            mf_replay_accum_sec: 0.0,
            mf_replay_audio_sample_idx: 0,
            video_encoder: None,
            audio_encoder: None,
            encode_rgba_scratch: Vec::new(),
            video_frame_pts: 0,
            audio_sample_pts: 0,
            audio_tick_accum_sec: 0.0,
            replay_buffer: ReplayBuffer::new(replay_cfg),
            streaming_timer: MonotonicTimer::new(),
            recording_timer: MonotonicTimer::new(),
            frame_stats: FrameStatsTracker::new(),
            sysinfo_monitor: AsyncSysinfoMonitor::spawn(),
            elapsed_sec: 0.0,
            tokio_rt,
            ws_handle: None,
            mcp_handle: None,
        };

        runtime.rebuild_all_runtimes();
        runtime
    }

    /// Initializes the GPU [`SceneCompositor`] sharing `eframe`'s `wgpu::Device` and `wgpu::Queue`,
    /// and registers the Preview and Program render targets as native `egui` textures.
    pub fn init_gpu(&mut self, render_state: &eframe::egui_wgpu::RenderState) {
        let (base_w, base_h, out_w, out_h) = {
            let eng = self.engine.read();
            let v = &eng.profile.video;
            (
                v.base_width.max(1),
                v.base_height.max(1),
                v.output_width.max(1),
                v.output_height.max(1),
            )
        };

        let adapter_name = render_state.adapter.get_info().name;
        let gpu_ctx = GpuContext::from_device_queue(
            Arc::new(render_state.device.clone()),
            Arc::new(render_state.queue.clone()),
            if adapter_name.is_empty() {
                "eframe-wgpu".to_owned()
            } else {
                adapter_name
            },
        );

        match SceneCompositor::new(gpu_ctx, base_w, base_h, out_w, out_h) {
            Ok(mut compositor) => {
                // Upload any already-available source frames immediately.
                for (&id, runtime) in &self.source_runtimes {
                    if let Some(frame) = runtime.video_frame() {
                        if frame.is_valid() {
                            let _ = compositor.upload_source_rgba(
                                id,
                                frame.width,
                                frame.height,
                                frame.generation,
                                &frame.data,
                            );
                        }
                    }
                }

                let (preview_id, program_id) = {
                    let mut renderer = render_state.renderer.write();
                    let preview_id = renderer.register_native_texture(
                        &render_state.device,
                        compositor.preview_target().unorm_view(),
                        wgpu::FilterMode::Linear,
                    );
                    let program_id = renderer.register_native_texture(
                        &render_state.device,
                        compositor.program_target().unorm_view(),
                        wgpu::FilterMode::Linear,
                    );
                    (preview_id, program_id)
                };

                self.preview_tex_id = Some(preview_id);
                self.program_tex_id = Some(program_id);
                self.preview_size = (base_w, base_h);
                self.program_size = (base_w, base_h);
                self.compositor = Some(compositor);
                info!(
                    base_w,
                    base_h, out_w, out_h, "initialized GPU SceneCompositor and egui textures"
                );
            }
            Err(err) => {
                warn!(error = %err, "failed to initialize GPU SceneCompositor");
            }
        }
    }

    /// Informs the runtime whether the Studio preview window is currently minimized or
    /// completely occluded behind a fullscreen/maximized foreground game so idle capture and
    /// GPU compositing drop to ~0% overhead without impacting active recordings or streams.
    pub fn set_preview_hidden(&mut self, hidden: bool) {
        self.preview_hidden = hidden;
    }

    /// Monotonic counter incremented whenever a video capture/source uploads a new frame
    /// or an active scene transition advances, allowing the UI thread to repaint at full
    /// 144/165/240/300 Hz when pixels change while idling cleanly on static screens.
    #[must_use]
    pub fn video_frame_generation(&self) -> u64 {
        self.video_frame_gen
    }

    /// Overrides the background capture worker pacing period (in nanoseconds) when throttling
    /// idle unfocused preview behind fullscreen games.
    pub fn set_capture_period_override_ns(&self, period_ns: u64) {
        self.capture_target_period_ns
            .store(period_ns.clamp(2_000_000, 250_000_000), Ordering::Relaxed);
    }

    /// Advances all sources, capture sessions, transitions, GPU compositing, audio mixing,
    /// recording/replay encoding, and telemetry metrics for one frame of length `dt_sec`.
    pub fn tick_and_render(
        &mut self,
        dt_sec: f32,
        render_state: Option<&eframe::egui_wgpu::RenderState>,
    ) {
        let frame_start = Instant::now();
        let dt = if dt_sec.is_finite() && dt_sec > 0.0 {
            dt_sec.min(0.25)
        } else {
            1.0 / 60.0
        };
        self.elapsed_sec += dt;

        // 0. Poll any background MP4 finalizers, drain queued MCP AI control commands, and sync
        //    compositor dimensions when called from the UI thread so egui textures stay synced.
        self.poll_finalizing_recordings();
        self.process_mcp_commands();
        if render_state.is_some() {
            self.sync_compositor_dimensions(render_state);
        }

        // 1. Collect active video/audio sources and check whether any output (recording,
        //    streaming, replay buffer, virtual cam) needs active compositing even while hidden.
        let (
            active_video_sources,
            active_audio_sources,
            any_output_active,
            profile_frame_interval_ns,
            has_active_transition,
            recording_active,
            recording_paused,
            streaming_active,
            replay_active,
            canvas_fps,
        ) = {
            let eng = self.engine.read();
            let any_out = (eng.recording && !eng.recording_paused)
                || eng.streaming
                || eng.replay_buffer_active
                || eng.virtual_cam_active;
            (
                collect_active_video_sources(&eng),
                collect_active_audio_sources(&eng),
                any_out,
                eng.profile.video.frame_interval_ns(),
                eng.active_transition.is_some(),
                eng.recording,
                eng.recording_paused,
                eng.streaming,
                eng.replay_buffer_active,
                eng.profile.video.fps(),
            )
        };
        let capture_needed = any_output_active || !self.preview_hidden;
        if any_output_active {
            self.capture_target_period_ns
                .store(profile_frame_interval_ns.max(2_000_000), Ordering::Relaxed);
        }

        // 2. Sync showing lifecycle and tick built-in SourceRuntimes: always notify
        //    `set_showing` on visibility transitions, always tick & drain audio sources
        //    (pushing into AudioMixer only when active in Program/Transition or global),
        //    and only tick/upload video frames for sources visible in active scenes.
        self.source_showing
            .retain(|id, _| self.source_runtimes.contains_key(id));

        self.dim_updates_scratch.clear();
        let mut any_video_updated = false;
        for (&id, runtime) in &mut self.source_runtimes {
            let is_active_video = active_video_sources.contains(&id);
            let has_audio = runtime.caps().contains(SourceCaps::AUDIO);

            if self.source_showing.get(&id).copied() != Some(is_active_video) {
                runtime.set_showing(is_active_video);
                self.source_showing.insert(id, is_active_video);
            }

            if !is_active_video && !has_audio {
                continue;
            }

            runtime.tick(dt);

            if is_active_video {
                if let Some(frame) = runtime.video_frame() {
                    if frame.is_valid() {
                        self.dim_updates_scratch.push((id, frame.width, frame.height));
                        let prev_gen = self.video_capture_gen.get(&id).copied().unwrap_or(0);
                        if prev_gen != frame.generation {
                            self.video_capture_gen.insert(id, frame.generation);
                            any_video_updated = true;
                        }
                        if let Some(compositor) = &mut self.compositor {
                            if let Err(err) = compositor.upload_source_rgba(
                                id,
                                frame.width,
                                frame.height,
                                frame.generation,
                                &frame.data,
                            ) {
                                debug!(?id, error = %err, "source RGBA upload skipped");
                            }
                        }
                    }
                }
            }

            if has_audio {
                let is_active_audio = active_audio_sources.contains(&id);
                for pkt in runtime.drain_audio() {
                    if is_active_audio && pkt.is_valid() && pkt.frames > 0 {
                        let audio_frame = AudioFrame {
                            planes: pkt.planes,
                            frames: pkt.frames,
                            sample_rate: pkt.sample_rate,
                            layout: pkt.layout,
                            timestamp_ns: pkt.timestamp_ns,
                        };
                        self.audio_mixer.push_source_audio_owned(id, audio_frame);
                    }
                }
            }
        }

        // 3. Lazy-open display/window/game/camera capture sessions for newly active scenes, gate
        //    worker threads so inactive scenes stay parked at 0% CPU / zero OS calls,
        //    and drain the latest captured RGBA/BGRA frames for active video sources.
        self.video_capture_attempted
            .retain(|id| active_video_sources.contains(id));

        let needs_lazy_capture_check = active_video_sources.iter().any(|id| {
            !self.video_captures.contains_key(id)
                && !self.video_capture_attempted.contains(id)
                && !self.source_runtimes.contains_key(id)
        });
        if needs_lazy_capture_check {
            let to_open: Vec<SourceId> = {
                let eng = self.engine.read();
                active_video_sources
                    .iter()
                    .copied()
                    .filter(|id| {
                        !self.video_captures.contains_key(id)
                            && !self.video_capture_attempted.contains(id)
                            && eng
                                .get_source(*id)
                                .is_some_and(|rec| is_video_capture_type(rec.type_id.as_str()))
                    })
                    .collect()
            };
            for id in to_open {
                self.open_capture_for_source(id);
            }
        }

        // Check which active video capture sources have an enabled Frame Blending filter.
        let mut active_blend_configs: Vec<(SourceId, u32, FrameBlendShape)> = Vec::new();
        if capture_needed && !self.video_captures.is_empty() {
            let eng = self.engine.read();
            for &id in self.video_captures.keys() {
                if !active_video_sources.contains(&id) {
                    continue;
                }
                if let Some(rec) = eng.get_source(id) {
                    for f in &rec.filters {
                        if f.enabled
                            && !f.is_audio
                            && let Some((fps, shape)) =
                                parse_frame_blend_filter(&f.type_id, &f.settings, canvas_fps)
                        {
                            active_blend_configs.push((id, fps, shape));
                            break;
                        }
                    }
                }
            }
        }

        let mut drained_subframes: Vec<CapturedFrameBuffer> = Vec::new();
        for (&id, capture) in &self.video_captures {
            let is_active = capture_needed && active_video_sources.contains(&id);
            capture.set_active(is_active);
            if !is_active {
                continue;
            }
            if let Some(&(_, blend_fps, blend_shape)) =
                active_blend_configs.iter().find(|&&(sid, _, _)| sid == id)
            {
                capture.set_blend_fps(blend_fps);
                drained_subframes.clear();
                capture.try_drain_frames(&mut drained_subframes);
                if let Some(last) = drained_subframes.last() {
                    let (w, h) = (last.width, last.height);
                    any_video_updated = true;
                    self.dim_updates_scratch.push((id, w, h));
                    let gen_slot = self.video_capture_gen.entry(id).or_insert(0);
                    *gen_slot = gen_slot.wrapping_add(1).max(1);
                    if let Some(compositor) = &mut self.compositor {
                        let refs: Vec<(bool, &[u8])> = drained_subframes
                            .iter()
                            .filter(|f| f.width == w && f.height == h)
                            .map(|f| (f.is_bgra, f.data.as_slice()))
                            .collect();
                        if let Err(err) = compositor.upload_blended_source_frames(
                            id,
                            w,
                            h,
                            *gen_slot,
                            &refs,
                            blend_shape,
                        ) {
                            debug!(?id, error = %err, "frame blending GPU upload skipped");
                        }
                    }
                    for f in drained_subframes.drain(..) {
                        capture.recycle_buffer(f.data);
                    }
                }
                continue;
            }

            capture.set_blend_fps(0);
            if let Some(compositor) = &mut self.compositor {
                compositor.clear_frame_blender(id);
            }
            if let Some(frame) = capture.try_take_frame() {
                any_video_updated = true;
                self.dim_updates_scratch.push((id, frame.width, frame.height));
                let gen_slot = self.video_capture_gen.entry(id).or_insert(0);
                *gen_slot = gen_slot.wrapping_add(1).max(1);
                if let Some(compositor) = &mut self.compositor {
                    if frame.is_bgra {
                        let _ = compositor.upload_source_bgra(
                            id,
                            frame.width,
                            frame.height,
                            *gen_slot,
                            &frame.data,
                        );
                    } else {
                        let _ = compositor.upload_source_rgba(
                            id,
                            frame.width,
                            frame.height,
                            *gen_slot,
                            &frame.data,
                        );
                    }
                }
                capture.recycle_buffer(frame.data);
            }
        }

        if any_video_updated || has_active_transition {
            self.video_frame_gen = self.video_frame_gen.wrapping_add(1);
        }

        // 4. Poll active audio capture sessions, draining every queue so stale audio never
        //    accumulates while inactive, and push captured chunks into AudioMixer ONLY for
        //    currently active audio sources (global channels + visible Program/Transition items).
        for (&id, session) in &mut self.audio_captures {
            let is_active_audio = active_audio_sources.contains(&id);
            self.capture_chunks_scratch.clear();
            if session.drain_chunks(&mut self.capture_chunks_scratch).is_ok() {
                if !is_active_audio {
                    self.capture_chunks_scratch.clear();
                    continue;
                }
                for chunk in self.capture_chunks_scratch.drain(..) {
                    if chunk.frames > 0 && !chunk.planes.is_empty() {
                        let audio_frame = AudioFrame {
                            planes: chunk.planes,
                            frames: chunk.frames,
                            sample_rate: chunk.sample_rate,
                            layout: chunk.layout,
                            timestamp_ns: chunk.timestamp_ns,
                        };
                        self.audio_mixer.push_source_audio_owned(id, audio_frame);
                    }
                }
            }
        }

        // 5. Sync source dimensions and advance active scene transitions inside StudioEngine
        //    (skip the exclusive write lock completely on steady-state frames with no changes!).
        let target_interval_ns = profile_frame_interval_ns;
        let needs_dim_or_tr_write = has_active_transition || !self.dim_updates_scratch.is_empty();
        if needs_dim_or_tr_write {
            let mut eng = self.engine.write();
            for &(id, w, h) in &self.dim_updates_scratch {
                if let Some(rec) = eng.get_source_mut(id) {
                    if rec.width != w || rec.height != h {
                        rec.width = w;
                        rec.height = h;
                    }
                }
            }
            if has_active_transition {
                eng.tick_transition(dt);
            }
        }

        // 6. Render GPU compositor frame (using single-submit compositing + compute NV12 readback
        //    during active hardware recording or hardware replay buffer, and throttling
        //    static-desktop idle redraws to 15 Hz so GPU usage drops to ~0% when nothing moves).
        let needs_output_pipeline =
            (recording_active && !recording_paused) || streaming_active || replay_active;
        let mf_recording_live = recording_active && !recording_paused && self.mf_recorder.is_some();
        let mf_replay_live = replay_active && self.mf_replay.is_some();
        let mf_nv12_live = mf_recording_live || mf_replay_live;

        let mut completed_nv12: Option<Vec<(u32, u32, Vec<u8>)>> = None;
        if capture_needed {
            let static_refresh_due = if mf_nv12_live {
                self.last_compositor_render.elapsed() >= Duration::from_millis(50)
            } else {
                self.last_compositor_render.elapsed() >= Duration::from_millis(66)
            };
            // During hardware MF recording/replay, skip GPU compositing + NV12 compute +
            // 3.1 MB PCIe readback on duplicate ticks where no new game frame arrived;
            // `MfMp4Recorder`'s 1-frame lookahead spans the exact wall-clock gap with 0 GPU cost!
            let should_render_gpu = if mf_nv12_live {
                any_video_updated || has_active_transition || static_refresh_due
            } else {
                needs_output_pipeline
                    || any_video_updated
                    || has_active_transition
                    || static_refresh_due
            };
            if mf_nv12_live {
                if let Some(mf) = &self.mf_recorder {
                    mf.drain_recycled_buffers(&mut self.mf_nv12_pool);
                }
                if let Some(rep) = &self.mf_replay {
                    rep.drain_recycled_buffers(&mut self.mf_nv12_pool);
                }
            }
            if should_render_gpu {
                self.last_compositor_render = Instant::now();
                if mf_nv12_live {
                    let target_mf_fps = if mf_recording_live && mf_replay_live {
                        self.mf_video_fps.max(self.mf_replay_video_fps).max(1)
                    } else if mf_recording_live {
                        self.mf_video_fps.max(1)
                    } else {
                        self.mf_replay_video_fps.max(1)
                    };
                    let rec_fps = f64::from(target_mf_fps);
                    let enqueue_now = if (canvas_fps - rec_fps).abs() <= 1.0 {
                        true
                    } else {
                        let mf_period = 1.0 / rec_fps;
                        let accum = if mf_recording_live {
                            &mut self.mf_video_accum_sec
                        } else {
                            &mut self.mf_replay_accum_sec
                        };
                        *accum += f64::from(dt);
                        if *accum >= mf_period * 0.92 {
                            *accum = (*accum - mf_period).max(0.0).min(mf_period);
                            true
                        } else {
                            false
                        }
                    };
                    if let Some(compositor) = &mut self.compositor {
                        let eng = self.engine.read();
                        match compositor.render_frame_and_poll_nv12_with_pool(
                            &eng,
                            self.elapsed_sec,
                            needs_output_pipeline,
                            enqueue_now,
                            &mut self.mf_nv12_pool,
                        ) {
                            Ok(frames) => completed_nv12 = Some(frames),
                            Err(err) => {
                                warn!(error = %err, "GPU compositor single-submit NV12 failed");
                            }
                        }
                    }
                } else if let Some(compositor) = &mut self.compositor {
                    let eng = self.engine.read();
                    if let Err(err) =
                        compositor.render_frame(&eng, self.elapsed_sec, needs_output_pipeline)
                    {
                        warn!(error = %err, "GPU compositor render_frame failed");
                    }
                }
            } else if mf_nv12_live {
                // Zero-GPU-submit poll to harvest any already-in-flight async NV12 readbacks
                // without issuing another render pass or compute dispatch on duplicate frames.
                if let Some(compositor) = &mut self.compositor {
                    let ready =
                        compositor.poll_async_output_nv12_with_pool(false, &mut self.mf_nv12_pool);
                    if !ready.is_empty() {
                        completed_nv12 = Some(ready);
                    }
                }
            }
        }

        // 7. Advance AudioMixer in 1024-sample quanta with zero per-quantum heap allocations.
        //    When hardware MF recording or MF replay buffer is live, lock audio quantum scheduling
        //    directly to the exact monotonic wall-clock timer so audio never drifts against video.
        let sample_rate = self.audio_mixer.info().sample_rate.max(1);
        let quantum_sec = AUDIO_FRAME_SIZE as f64 / f64::from(sample_rate);
        let sw_replay_active = replay_active && !mf_replay_live;
        let need_encoded_packets = (recording_active && !recording_paused) || sw_replay_active;
        if need_encoded_packets && (self.recording_session.is_some() || sw_replay_active) {
            self.ensure_encoders();
        }

        let mut quanta_ran = 0usize;
        if mf_recording_live || mf_replay_live {
            let (elapsed_ns, current_samples) = if mf_recording_live {
                (self.recording_timer.elapsed().as_nanos(), self.mf_audio_sample_idx)
            } else {
                (
                    self.mf_replay_timer.elapsed().as_nanos(),
                    self.mf_replay_audio_sample_idx,
                )
            };
            let target_samples =
                ((elapsed_ns * u128::from(sample_rate)) / 1_000_000_000) as u64;
            let mut running_samples = current_samples;
            while running_samples.saturating_add(AUDIO_FRAME_SIZE as u64) <= target_samples
                && quanta_ran < MAX_AUDIO_QUANTA_PER_FRAME
            {
                quanta_ran += 1;
                let mixed = match self.mixed_audio_scratch.take() {
                    Some(mut buf) => {
                        self.audio_mixer.mix_tick_into(&mut buf);
                        buf
                    }
                    None => self.audio_mixer.mix_tick(),
                };
                let frames_mixed = mixed.tracks[0].frames as u64;
                running_samples = running_samples.saturating_add(frames_mixed);
                if mf_recording_live {
                    if let Some(mf) = &self.mf_recorder {
                        let ts_hns = (i128::from(self.mf_audio_sample_idx) * 10_000_000
                            / i128::from(sample_rate)) as i64;
                        self.mf_audio_sample_idx =
                            self.mf_audio_sample_idx.saturating_add(frames_mixed);
                        mf.try_push_audio_planar(
                            &mixed.tracks[0].planes,
                            mixed.tracks[0].frames,
                            ts_hns,
                        );
                    }
                }
                if mf_replay_live {
                    if let Some(rep) = &mut self.mf_replay {
                        self.mf_replay_audio_sample_idx =
                            self.mf_replay_audio_sample_idx.saturating_add(frames_mixed);
                        rep.push_audio_planar(&mixed.tracks[0].planes, mixed.tracks[0].frames);
                    }
                }
                if sw_replay_active {
                    if let Some(audio_enc) = &mut self.audio_encoder {
                        let pts = self.audio_sample_pts;
                        let ts_usec =
                            (i128::from(pts) * 1_000_000 / i128::from(sample_rate)) as i64;
                        self.audio_sample_pts = self
                            .audio_sample_pts
                            .saturating_add(mixed.tracks[0].frames as i64);
                        if let Ok(pkts) =
                            audio_enc.encode_planar(&mixed.tracks[0].planes, pts, ts_usec)
                        {
                            self.dispatch_encoded_packets(pkts, false, true);
                        }
                    }
                }
                self.mixed_audio_scratch = Some(mixed);
            }
        } else {
            self.audio_tick_accum_sec += f64::from(dt);
            while self.audio_tick_accum_sec >= quantum_sec
                && quanta_ran < MAX_AUDIO_QUANTA_PER_FRAME
            {
                self.audio_tick_accum_sec -= quantum_sec;
                quanta_ran += 1;
                let mixed = match self.mixed_audio_scratch.take() {
                    Some(mut buf) => {
                        self.audio_mixer.mix_tick_into(&mut buf);
                        buf
                    }
                    None => self.audio_mixer.mix_tick(),
                };

                if need_encoded_packets && (self.recording_session.is_some() || sw_replay_active) {
                    if let Some(audio_enc) = &mut self.audio_encoder {
                        let pts = self.audio_sample_pts;
                        let ts_usec =
                            (i128::from(pts) * 1_000_000 / i128::from(sample_rate)) as i64;
                        self.audio_sample_pts = self
                            .audio_sample_pts
                            .saturating_add(mixed.tracks[0].frames as i64);
                        if let Ok(pkts) =
                            audio_enc.encode_planar(&mixed.tracks[0].planes, pts, ts_usec)
                        {
                            self.dispatch_encoded_packets(
                                pkts,
                                recording_active
                                    && !recording_paused
                                    && self.recording_session.is_some(),
                                sw_replay_active,
                            );
                        }
                    }
                }
                self.mixed_audio_scratch = Some(mixed);
            }
        }
        if quanta_ran == 0 {
            self.audio_mixer.tick_idle_meters(dt);
        }

        // 8. Dispatch completed GPU NV12 frames to the active hardware MF recorder and/or
        //    hardware MF Replay Buffer locked to exact wall-clock slots so both stay 1:1 synced.
        if let Some(completed) = completed_nv12 {
            if mf_recording_live && mf_replay_live {
                // Feed hardware Replay Buffer with recycled copies, then move originals to recorder.
                if let Some(rep) = &mut self.mf_replay {
                    let rf = i128::from(self.mf_replay_video_fps.max(1));
                    let r_elapsed = (self.mf_replay_timer.elapsed().as_nanos() / 100) as i128;
                    let r_wall = ((r_elapsed * rf) / 10_000_000).max(0) as u64;
                    for (w, h, nv12) in &completed {
                        let mut copy = self.mf_nv12_pool.pop().unwrap_or_default();
                        if copy.len() == nv12.len() {
                            copy.copy_from_slice(nv12);
                        } else {
                            copy.clear();
                            copy.reserve(nv12.len());
                            copy.extend_from_slice(nv12);
                        }
                        let slot = self.mf_replay_frame_idx.max(r_wall.saturating_sub(2));
                        let ts_hns = (i128::from(slot) * 10_000_000 / rf) as i64;
                        let next_ts_hns = (i128::from(slot + 1) * 10_000_000 / rf) as i64;
                        let dur_hns = (next_ts_hns - ts_hns).max(1);
                        if rep.push_video_nv12(copy, *w, *h, ts_hns, dur_hns) {
                            self.mf_replay_frame_idx = slot.saturating_add(1);
                        }
                    }
                }
            }

            if mf_recording_live {
                if let Some(mf) = &self.mf_recorder {
                    let fps = i128::from(self.mf_video_fps.max(1));
                    let elapsed_hns = (self.recording_timer.elapsed().as_nanos() / 100) as i128;
                    let wall_slot = ((elapsed_hns * fps) / 10_000_000).max(0) as u64;
                    const PIPELINE_SLACK: u64 = 2;

                    // Assign each unique rendered frame its exact monotonic wall-clock slot without
                    // burst-duplicating 3.1 MB NV12 copies (`MfMp4Recorder`'s 1-frame lookahead
                    // automatically spans any inter-frame gap in MP4 durations with zero GPU/CPU cost).
                    let total_completed = completed.len() as u64;
                    let base_wall = wall_slot
                        .saturating_sub(PIPELINE_SLACK)
                        .saturating_sub(total_completed.saturating_sub(1));
                    for (idx, (w, h, nv12)) in completed.into_iter().enumerate() {
                        let target_slot = base_wall.saturating_add(idx as u64);
                        let slot = self.mf_video_frame_idx.max(target_slot);
                        let ts_hns = (i128::from(slot) * 10_000_000 / fps) as i64;
                        let next_ts_hns = (i128::from(slot + 1) * 10_000_000 / fps) as i64;
                        let dur_hns = (next_ts_hns - ts_hns).max(1);
                        if mf.try_push_video_nv12(nv12, w, h, ts_hns, dur_hns) {
                            self.mf_video_frame_idx = slot.saturating_add(1);
                        }
                    }
                }
            } else if mf_replay_live {
                if let Some(rep) = &mut self.mf_replay {
                    let fps = i128::from(self.mf_replay_video_fps.max(1));
                    let elapsed_hns = (self.mf_replay_timer.elapsed().as_nanos() / 100) as i128;
                    let wall_slot = ((elapsed_hns * fps) / 10_000_000).max(0) as u64;
                    const PIPELINE_SLACK: u64 = 2;
                    for (w, h, nv12) in completed {
                        let slot = self
                            .mf_replay_frame_idx
                            .max(wall_slot.saturating_sub(PIPELINE_SLACK));
                        let ts_hns = (i128::from(slot) * 10_000_000 / fps) as i64;
                        let next_ts_hns = (i128::from(slot + 1) * 10_000_000 / fps) as i64;
                        let dur_hns = (next_ts_hns - ts_hns).max(1);
                        if rep.push_video_nv12(nv12, w, h, ts_hns, dur_hns) {
                            self.mf_replay_frame_idx = slot.saturating_add(1);
                        }
                    }
                }
            }
        }
        if need_encoded_packets && (self.recording_session.is_some() || sw_replay_active) {
            self.encode_and_dispatch_video_frame(
                recording_active && !recording_paused && self.recording_session.is_some(),
                sw_replay_active,
            );
        }
        self.replay_buffer_bytes = self
            .mf_replay
            .as_ref()
            .map_or_else(|| self.replay_buffer.total_bytes(), MfReplayBuffer::total_bytes);

        // 9. Update FrameStatsTracker and TelemetrySnapshot using non-blocking sysinfo cache.
        let work_time_ns = frame_start
            .elapsed()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        let frame_delta_ns = (f64::from(dt) * 1_000_000_000.0) as u64;
        self.frame_stats
            .record_frame(work_time_ns, frame_delta_ns, target_interval_ns);

        let sys_metrics = self.sysinfo_monitor.try_read();

        let rec_stats = self.recording_session.as_ref().map(RecordingSession::stats);
        let mf_stats = self.mf_recorder.as_ref().map(MfMp4Recorder::stats);
        let stream_elapsed_secs = self.streaming_timer.elapsed().as_secs();

        {
            let mut eng = self.engine.write();
            eng.telemetry.target_fps = eng.profile.video.fps();
            self.frame_stats.apply_to_snapshot(&mut eng.telemetry);

            if let Some((cpu, mem)) = sys_metrics {
                eng.telemetry.cpu_usage_percent = cpu;
                eng.telemetry.memory_usage_mb = mem;
            }

            if let Some(ms) = mf_stats {
                eng.telemetry.record.active = ms.active;
                eng.telemetry.record.paused = ms.paused;
                eng.telemetry.record.total_frames = ms.frames_encoded;
                eng.telemetry.record.dropped_frames = ms.frames_dropped;
                eng.telemetry.record.total_bytes = ms.bytes_written;
                eng.telemetry.record.active_duration_secs = self.recording_timer.elapsed().as_secs();
                eng.telemetry.record.bitrate_kbps = if eng.telemetry.record.active_duration_secs > 0
                {
                    (ms.bytes_written as f64 * 8.0)
                        / (eng.telemetry.record.active_duration_secs as f64 * 1000.0)
                } else {
                    0.0
                };
            } else if let Some(rs) = rec_stats {
                eng.telemetry.record.active = rs.active;
                eng.telemetry.record.paused = rs.paused;
                eng.telemetry.record.total_frames = rs.total_frames;
                eng.telemetry.record.dropped_frames = rs.dropped_frames;
                eng.telemetry.record.total_bytes = rs.total_bytes;
                eng.telemetry.record.bitrate_kbps = rs.bitrate_kbps;
                eng.telemetry.record.active_duration_secs = rs.elapsed_secs;
            } else {
                eng.telemetry.record.active = false;
                eng.telemetry.record.paused = false;
            }

            if eng.streaming {
                let target_kbps = f64::from(eng.profile.simple_output.video_bitrate_kbps)
                    + f64::from(eng.profile.simple_output.audio_bitrate_kbps);
                let frame_bytes = ((target_kbps * 1000.0 / 8.0) * f64::from(dt)).round() as u64;
                eng.telemetry.stream.active = true;
                eng.telemetry.stream.active_duration_secs = stream_elapsed_secs;
                eng.telemetry.stream.total_frames =
                    eng.telemetry.stream.total_frames.saturating_add(1);
                eng.telemetry.stream.total_bytes =
                    eng.telemetry.stream.total_bytes.saturating_add(frame_bytes);
                eng.telemetry.stream.bitrate_kbps = target_kbps;
                eng.telemetry.encode_total_frames =
                    eng.telemetry.encode_total_frames.saturating_add(1);
            } else {
                eng.telemetry.stream.active = false;
            }
        }
    }

    /// Creates a new source of `type_id`, adds it to the currently editable scene,
    /// instantiates its live runtime or capture session, and registers it with [`AudioMixer`]
    /// when audio-capable.
    ///
    /// Supports all six built-in [`SourceRegistry`] types (`"color_source"`, `"image_source"`,
    /// `"slideshow"`, `"text_source"`, `"test_pattern"`, `"media_source"`), all OBS capture
    /// sources (`"game_capture"`, `"window_capture"`, `"display_capture"`,
    /// `"process_audio_capture"`, `"audio_input_capture"`, `"audio_output_capture"`,
    /// `"camera_capture"`), `"browser_source"`, nested `"scene"`, and `"group"` sources.
    pub fn create_and_add_source(&mut self, type_id: &str, name: &str) -> Option<SourceId> {
        let trimmed_name = name.trim();

        // Special OBS composite sources: nested Scene and empty Group.
        if type_id == "scene" {
            let mut eng = self.engine.write();
            let target_scene = eng
                .active_edit_scene_id()
                .or_else(|| eng.collection.scenes.first().map(|s| s.id))?;
            let (base_w, base_h) = (
                eng.profile.video.base_width.max(1),
                eng.profile.video.base_height.max(1),
            );

            // Prefer an existing scene matching `name` (other than the active scene), then
            // the first other scene, falling back to a scene matching `name` or the first scene.
            let linked = eng
                .collection
                .scenes
                .iter()
                .find(|s| !trimmed_name.is_empty() && s.name == trimmed_name && s.id != target_scene)
                .or_else(|| {
                    eng.collection
                        .scenes
                        .iter()
                        .find(|s| s.id != target_scene)
                })
                .or_else(|| {
                    eng.collection
                        .scenes
                        .iter()
                        .find(|s| !trimmed_name.is_empty() && s.name == trimmed_name)
                })
                .or_else(|| eng.collection.scenes.first())
                .map(|s| (s.id, s.name.clone()))?;

            let (linked_scene_id, linked_scene_name) = linked;
            let src_id = SourceId::from_uuid(linked_scene_id.as_uuid());

            if eng.get_source(src_id).is_none() {
                let unique_name = make_unique_source_name(&eng, &linked_scene_name);
                let mut rec = SourceRecord::new(
                    "scene",
                    unique_name.clone(),
                    SourceKind::Scene,
                    SourceCaps::VIDEO | SourceCaps::COMPOSITE,
                );
                rec.id = src_id;
                rec.width = base_w;
                rec.height = base_h;
                eng.collection.sources.push(rec);
                eng.events.publish(EngineEvent::InputCreated {
                    id: src_id,
                    name: unique_name,
                    kind: "scene".to_owned(),
                });
            }

            let _ = eng.add_source_to_scene(target_scene, src_id);
            return Some(src_id);
        }

        if type_id == "group" {
            let mut eng = self.engine.write();
            let base_name = if trimmed_name.is_empty() {
                "Group"
            } else {
                trimmed_name
            };
            let unique_name = make_unique_source_name(&eng, base_name);
            let id = eng
                .create_source("group", unique_name, SourceKind::Group, SourceCaps::VIDEO)
                .ok()?;
            let target_scene = eng
                .active_edit_scene_id()
                .or_else(|| eng.collection.scenes.first().map(|s| s.id));
            if let Some(scene_id) = target_scene {
                if let Ok(item_id) = eng.add_source_to_scene(scene_id, id) {
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        if let Some(item) = scene.get_item_mut(item_id) {
                            item.group_children = Some(Vec::new());
                        }
                    }
                }
            }
            return Some(id);
        }

        let builtin_id = canonical_builtin_type_id(type_id);
        let (caps, default_settings, is_builtin, initial_dims) = match builtin_id
            .and_then(SourceRegistry::create)
        {
            Some(rt) => (rt.caps(), rt.default_settings(), true, None),
            None => match type_id {
                "display_capture"
                | "monitor_capture"
                | "xshm_input"
                | "screen_capture"
                | "pipewire-desktop-capture-source" => {
                    let mut s = Settings::new();
                    s.set_default_i64("method", 0);
                    s.set_default_bool("cursor", true);
                    s.set_default_bool("capture_cursor", true);
                    s.set_default_bool("force_sdr", false);
                    if let Some(first) = self.list_capture_targets(CaptureKind::Display).first() {
                        s.set_str("monitor_id", first.id.as_str());
                        s.set_str("target_id", first.id.as_str());
                    }
                    (SourceCaps::VIDEO | SourceCaps::ASYNC, s, false, None)
                }
                "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
                    let mut s = Settings::new();
                    s.set_default_i64("method", 0);
                    s.set_default_bool("cursor", true);
                    s.set_default_bool("capture_cursor", true);
                    s.set_default_bool("client_area", true);
                    s.set_default_bool("force_sdr", false);
                    s.set_default_i64("priority", 0);
                    if let Some(first) = self.list_capture_targets(CaptureKind::Window).first() {
                        s.set_str("window", first.id.as_str());
                        s.set_str("target_id", first.id.as_str());
                    }
                    (SourceCaps::VIDEO | SourceCaps::ASYNC, s, false, None)
                }
                "game_capture" => {
                    let mut s = Settings::new();
                    s.set_default_str("capture_mode", "any_fullscreen");
                    s.set_default_i64("priority", 2);
                    s.set_default_bool("sli_compatibility", false);
                    s.set_default_bool("capture_cursor", true);
                    s.set_default_bool("cursor", true);
                    s.set_default_bool("allow_transparency", false);
                    s.set_default_bool("limit_framerate", false);
                    s.set_default_bool("anti_cheat_hook", true);
                    s.set_default_bool("capture_overlays", false);
                    s.set_default_i64("hook_rate", 1);
                    s.set_default_bool("force_sdr", false);
                    s.set_default_bool("capture_audio", false);
                    if let Some(first) = self.list_capture_targets(CaptureKind::Window).first() {
                        s.set_default_str("window", first.id.as_str());
                    }
                    (SourceCaps::VIDEO | SourceCaps::ASYNC, s, false, None)
                }
                "process_audio_capture" | "wasapi_process_output_capture" => {
                    let mut s = Settings::new();
                    s.set_default_i64("priority", 2);
                    let targets = self.list_capture_targets(CaptureKind::ProcessAudio);
                    let first_target = targets.first().cloned().or_else(|| {
                        self.list_capture_targets(CaptureKind::Window)
                            .into_iter()
                            .next()
                    });
                    if let Some(first) = first_target {
                        s.set_str("window", first.id.as_str());
                        s.set_str("target_id", first.id.as_str());
                    }
                    (SourceCaps::AUDIO, s, false, None)
                }
                "audio_input_capture"
                | "wasapi_input_capture"
                | "pulse_input_capture"
                | "coreaudio_input_capture"
                | "alsa_input_capture" => {
                    let mut s = Settings::new();
                    s.set_default_str("device_id", "default");
                    s.set_default_bool("use_device_timing", false);
                    (SourceCaps::AUDIO, s, false, None)
                }
                "audio_output_capture"
                | "wasapi_output_capture"
                | "pulse_output_capture"
                | "coreaudio_output_capture" => {
                    let mut s = Settings::new();
                    s.set_default_str("device_id", "default");
                    s.set_default_bool("use_device_timing", false);
                    (SourceCaps::AUDIO, s, false, None)
                }
                "camera_capture"
                | "dshow_input"
                | "v4l2_input"
                | "av_capture_input"
                | "av_capture_input_v2"
                | "video_capture" => {
                    let mut s = Settings::new();
                    s.set_default_i64("res_type", 0);
                    s.set_default_str("resolution", "1280x720");
                    s.set_default_i64("frame_interval", 0);
                    s.set_default_i64("video_format", 0);
                    s.set_default_str("color_space", "default");
                    s.set_default_str("color_range", "default");
                    s.set_default_i64("buffering", 0);
                    s.set_default_bool("flip_vertically", false);
                    s.set_default_i64("audio_output_mode", 0);
                    if let Some(first) = self.list_capture_targets(CaptureKind::Camera).first() {
                        s.set_str("video_device_id", first.id.as_str());
                        s.set_str("target_id", first.id.as_str());
                    }
                    (SourceCaps::VIDEO | SourceCaps::ASYNC, s, false, Some((1280, 720)))
                }
                "browser_source" => {
                    let mut s = Settings::new();
                    s.set_default_bool("is_local_file", false);
                    s.set_default_str("local_file", "");
                    s.set_default_str("url", "https://obsproject.com/browser-source");
                    s.set_default_i64("width", 800);
                    s.set_default_i64("height", 600);
                    s.set_default_bool("fps_custom", false);
                    s.set_default_i64("fps", 30);
                    s.set_default_bool("reroute_audio", false);
                    s.set_default_str(
                        "css",
                        "body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }",
                    );
                    s.set_default_bool("shutdown", false);
                    s.set_default_bool("restart_when_active", false);
                    s.set_default_i64("webpage_control_level", 1);
                    (
                        SourceCaps::VIDEO | SourceCaps::CUSTOM_DRAW,
                        s,
                        false,
                        Some((800, 600)),
                    )
                }
                _ => {
                    warn!(type_id, "unsupported source type_id");
                    return None;
                }
            },
        };

        let base_name = if trimmed_name.is_empty() {
            type_id
        } else {
            trimmed_name
        };

        let source_id = {
            let mut eng = self.engine.write();
            let unique_name = make_unique_source_name(&eng, base_name);
            let id = eng
                .create_source(type_id, unique_name, SourceKind::Input, caps)
                .ok()?;

            if let Some(rec) = eng.get_source_mut(id) {
                rec.settings = default_settings;
                if let Some((w, h)) = initial_dims {
                    rec.width = w;
                    rec.height = h;
                }
            }

            let target_scene = eng
                .active_edit_scene_id()
                .or_else(|| eng.collection.scenes.first().map(|s| s.id));
            if let Some(scene_id) = target_scene {
                let _ = eng.add_source_to_scene(scene_id, id);
            }
            id
        };

        if is_builtin {
            let settings = self
                .engine
                .read()
                .get_source(source_id)
                .map(|r| r.settings.clone())
                .unwrap_or_default();
            let canonical = builtin_id.unwrap_or(type_id);
            if let Some(rt) = SourceRegistry::create_with_settings(canonical, &settings) {
                if let Some(frame) = rt.video_frame() {
                    if frame.is_valid() {
                        if let Some(rec) = self.engine.write().get_source_mut(source_id) {
                            rec.width = frame.width;
                            rec.height = frame.height;
                        }
                        if let Some(compositor) = &mut self.compositor {
                            let _ = compositor.upload_source_rgba(
                                source_id,
                                frame.width,
                                frame.height,
                                frame.generation,
                                &frame.data,
                            );
                        }
                    }
                }
                self.source_runtimes.insert(source_id, rt);
            }
        } else if is_capture_type(type_id) {
            self.open_capture_for_source(source_id);
        }

        if caps.contains(SourceCaps::AUDIO) {
            self.sync_source_audio(source_id);
            self.sync_source_filters(source_id);
        }

        Some(source_id)
    }

    /// Pushes updated [`robs_core::SourceRecord::settings`] for `id` into its live [`SourceRuntime`]
    /// or active capture session.
    pub fn sync_source_settings(&mut self, id: SourceId) {
        let Some((type_id, settings)) = self
            .engine
            .read()
            .get_source(id)
            .map(|rec| (rec.type_id.clone(), rec.settings.clone()))
        else {
            return;
        };

        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.apply_settings(&settings);
            if let Some(frame) = rt.video_frame() {
                if frame.is_valid() {
                    if let Some(rec) = self.engine.write().get_source_mut(id) {
                        rec.width = frame.width;
                        rec.height = frame.height;
                    }
                    if let Some(compositor) = &mut self.compositor {
                        let _ = compositor.upload_source_rgba(
                            id,
                            frame.width,
                            frame.height,
                            frame.generation,
                            &frame.data,
                        );
                    }
                }
            }
            return;
        }

        if is_capture_type(type_id.as_str()) {
            self.video_capture_attempted.remove(&id);
            self.open_capture_for_source(id);
            return;
        }

        if type_id == "browser_source" {
            let w = settings.get_i64("width");
            let h = settings.get_i64("height");
            let reroute_audio = settings.get_bool("reroute_audio");
            {
                let mut eng = self.engine.write();
                if let Some(rec) = eng.get_source_mut(id) {
                    if w > 0 {
                        rec.width = (w as u32).clamp(1, 8192);
                    }
                    if h > 0 {
                        rec.height = (h as u32).clamp(1, 8192);
                    }
                    if reroute_audio {
                        rec.caps.insert(SourceCaps::AUDIO);
                    } else {
                        rec.caps.remove(SourceCaps::AUDIO);
                    }
                }
            }
            self.sync_source_audio(id);
            if reroute_audio {
                self.sync_source_filters(id);
            }
        }
    }

    /// Synchronizes [`robs_core::SourceRecord::audio`] for `id` into [`Self::audio_mixer`].
    pub fn sync_source_audio(&mut self, id: SourceId) {
        let Some((has_audio, audio_cfg)) = self
            .engine
            .read()
            .get_source(id)
            .map(|rec| (rec.has_audio(), source_audio_to_mixer_config(&rec.audio)))
        else {
            return;
        };

        if !has_audio {
            self.audio_mixer.remove_source(id);
            return;
        }

        if self.audio_mixer.source_config(id).is_some() {
            self.audio_mixer.update_source_config(id, audio_cfg);
        } else {
            self.audio_mixer.register_source(id, audio_cfg);
        }
    }

    /// Rebuilds the [`robs_audio::AudioFilterChain`] in [`Self::audio_mixer`] for `id`
    /// from its persisted [`robs_core::SourceRecord::filters`].
    pub fn sync_source_filters(&mut self, id: SourceId) {
        let Some((has_audio, audio_cfg, filters)) = self.engine.read().get_source(id).map(|rec| {
            (
                rec.has_audio(),
                source_audio_to_mixer_config(&rec.audio),
                rec.filters.clone(),
            )
        }) else {
            return;
        };

        if !has_audio {
            return;
        }

        if self.audio_mixer.source_config(id).is_none() {
            self.audio_mixer.register_source(id, audio_cfg);
        }

        if let Some(chain) = self.audio_mixer.source_filters_mut(id) {
            chain.clear();
            for rec in &filters {
                if !rec.is_audio {
                    continue;
                }
                if let Some(filter) = build_audio_filter_from_record(rec) {
                    chain.push(filter);
                }
            }
        }
    }

    /// Returns the latest post-filter [`VolmeterSnapshot`] for source `id`.
    #[must_use]
    pub fn volmeter_for(&self, id: SourceId) -> VolmeterSnapshot {
        self.audio_mixer.volmeter_snapshot(id).unwrap_or_default()
    }

    /// Synchronizes `engine.profile.audio_devices` (`desktop_audio_1..2`, `mic_aux_1..4`)
    /// from the 6 OBS Global Audio Device slots present in `engine.collection.sources`.
    ///
    /// Matches sources explicitly tagged with `settings.obs_global_channel`
    /// (`DesktopAudioDevice1..2`, `AuxAudioDevice1..4`) first, and falls back to
    /// unreferenced `audio_output_capture` / `audio_input_capture` sources in collection
    /// order so collections migrated prior to channel tagging populate Settings -> Audio 1:1.
    pub fn sync_global_audio_devices_from_collection(&mut self) {
        let mut eng = self.engine.write();
        let all_referenced = collect_all_scene_referenced_sources(&eng);
        let slot_ids = find_global_audio_slot_sources(&eng, &all_referenced);

        let resolve_slot_device = |slot_id: Option<SourceId>| -> String {
            match slot_id.and_then(|id| eng.get_source(id)) {
                Some(src) => {
                    let dev = src.settings.get_str("device_id").trim();
                    if dev.is_empty() {
                        "default".to_owned()
                    } else {
                        dev.to_owned()
                    }
                }
                None => "disabled".to_owned(),
            }
        };

        let values = [
            resolve_slot_device(slot_ids[0]),
            resolve_slot_device(slot_ids[1]),
            resolve_slot_device(slot_ids[2]),
            resolve_slot_device(slot_ids[3]),
            resolve_slot_device(slot_ids[4]),
            resolve_slot_device(slot_ids[5]),
        ];

        let dev_cfg = &mut eng.profile.audio_devices;
        dev_cfg.desktop_audio_1 = values[0].clone();
        dev_cfg.desktop_audio_2 = values[1].clone();
        dev_cfg.mic_aux_1 = values[2].clone();
        dev_cfg.mic_aux_2 = values[3].clone();
        dev_cfg.mic_aux_3 = values[4].clone();
        dev_cfg.mic_aux_4 = values[5].clone();
    }

    /// Applies `engine.profile.audio_devices` (`desktop_audio_1..2`, `mic_aux_1..4`)
    /// back into `engine.collection.sources`, live audio capture sessions, and
    /// [`Self::audio_mixer`].
    ///
    /// - Slots set to `"disabled"` or empty remove any matching global audio source,
    ///   drop its active capture session, and unregister it from [`Self::audio_mixer`].
    /// - Slots set to `"default"` or a specific device ID update the matching global
    ///   source (or create a new global `audio_output_capture`/`audio_input_capture`
    ///   source tagged with `obs_global_channel`), re-open its capture session, and
    ///   synchronize it with [`Self::audio_mixer`].
    pub fn apply_global_audio_devices_to_collection(&mut self) {
        let mut removed_ids: Vec<SourceId> = Vec::new();
        let mut active_ids: Vec<SourceId> = Vec::new();

        {
            let mut eng = self.engine.write();
            let desired_devices = [
                eng.profile.audio_devices.desktop_audio_1.clone(),
                eng.profile.audio_devices.desktop_audio_2.clone(),
                eng.profile.audio_devices.mic_aux_1.clone(),
                eng.profile.audio_devices.mic_aux_2.clone(),
                eng.profile.audio_devices.mic_aux_3.clone(),
                eng.profile.audio_devices.mic_aux_4.clone(),
            ];

            let all_referenced = collect_all_scene_referenced_sources(&eng);
            let slot_ids = find_global_audio_slot_sources(&eng, &all_referenced);

            for (idx, slot) in OBS_GLOBAL_AUDIO_SLOTS.iter().enumerate() {
                let desired = desired_devices[idx].trim();
                let is_disabled = desired.is_empty() || desired.eq_ignore_ascii_case("disabled");

                if is_disabled {
                    if let Some(existing_id) = slot_ids[idx] {
                        eng.collection.sources.retain(|s| s.id != existing_id);
                        removed_ids.push(existing_id);
                    }
                } else if let Some(existing_id) = slot_ids[idx] {
                    if let Some(rec) = eng.get_source_mut(existing_id) {
                        rec.settings.set_str("device_id", desired);
                        rec.settings.set_str("obs_global_channel", slot.channel_key);
                        rec.caps.insert(SourceCaps::AUDIO);
                    }
                    active_ids.push(existing_id);
                } else {
                    let unique_name = make_unique_source_name(&eng, slot.default_name);
                    let mut rec = SourceRecord::new(
                        slot.type_id,
                        unique_name,
                        SourceKind::Input,
                        SourceCaps::AUDIO | SourceCaps::DO_NOT_DUPLICATE,
                    );
                    rec.settings.set_str("device_id", desired);
                    rec.settings.set_bool("use_device_timing", false);
                    rec.settings.set_str("obs_global_channel", slot.channel_key);
                    let new_id = rec.id;
                    eng.collection.sources.push(rec);
                    active_ids.push(new_id);
                }
            }
        }

        for id in removed_ids {
            self.audio_captures.remove(&id);
            self.audio_mixer.remove_source(id);
        }

        for id in active_ids {
            self.open_capture_for_source(id);
            self.sync_source_audio(id);
            self.sync_source_filters(id);
        }
    }

    /// Starts a crash-safe Hybrid MP4 (or MOV/FLV) local recording session in the
    /// configured recording directory and returns the output file path.
    ///
    /// # Errors
    ///
    /// Returns a descriptive error string if recording is already active, the output
    /// directory cannot be created, or the container muxer fails to open.
    pub fn start_recording(&mut self) -> Result<PathBuf, String> {
        self.poll_finalizing_recordings();
        if self.recording_session.is_some() || self.mf_recorder.is_some() {
            return Err("Recording is already active".to_owned());
        }
        if self.is_finalizing_recording() {
            return Err("Previous recording is still finalizing; please wait a moment".to_owned());
        }

        let (
            out_dir,
            format_str,
            filename_pattern,
            split_bytes,
            split_secs,
            out_w,
            out_h,
            fps_num,
            fps_den,
            video_bitrate_kbps,
            audio_bitrate_kbps,
            sample_rate,
            channels,
            rec_encoder_name,
            rec_rate_control,
            rec_cq_level,
            rec_preset,
            rec_tune,
            rec_keyint_sec,
        ) = {
            let eng = self.engine.read();
            let dir = resolve_recording_dir(&eng.profile, &self.config_dir);
            let (
                format_str,
                filename_pattern,
                v_kbps,
                a_kbps,
                rec_encoder_name,
                rec_rate_control,
                rec_cq_level,
                rec_preset,
                rec_tune,
                rec_keyint_sec,
            ) = match eng.profile.output_mode {
                OutputMode::Simple => (
                    eng.profile.simple_output.recording_format.clone(),
                    eng.profile.advanced_output.filename_formatting.clone(),
                    eng.profile.simple_output.video_bitrate_kbps.max(20_000),
                    eng.profile.simple_output.audio_bitrate_kbps.max(160),
                    eng.profile.simple_output.video_encoder.clone(),
                    "CQP".to_owned(),
                    18u32,
                    eng.profile.simple_output.encoder_preset.clone(),
                    "hq".to_owned(),
                    2u32,
                ),
                OutputMode::Advanced => {
                    let adv = &eng.profile.advanced_output;
                    let enc_name = if adv.rec_video_encoder.trim().is_empty()
                        || adv.rec_video_encoder.eq_ignore_ascii_case("Use stream encoder")
                    {
                        adv.video_encoder.clone()
                    } else {
                        adv.rec_video_encoder.clone()
                    };
                    let base_kbps = adv
                        .rec_bitrate_kbps
                        .max(adv.ffmpeg_video_bitrate_kbps)
                        .max(20_000);
                    (
                        adv.record_format.clone(),
                        adv.filename_formatting.clone(),
                        base_kbps,
                        adv.track_bitrates[0].max(160),
                        enc_name,
                        adv.rec_rate_control.clone(),
                        adv.rec_cq_level,
                        adv.rec_preset.clone(),
                        adv.rec_tune.clone(),
                        adv.rec_keyint_sec,
                    )
                }
            };
            let split_bytes = if eng.profile.output_mode == OutputMode::Advanced {
                eng.profile
                    .advanced_output
                    .split_size_mb
                    .map(|mb| mb.saturating_mul(1024 * 1024))
            } else {
                None
            };
            let split_secs = if eng.profile.output_mode == OutputMode::Advanced {
                eng.profile
                    .advanced_output
                    .split_time_secs
                    .map(u64::from)
            } else {
                None
            };
            (
                dir,
                format_str,
                filename_pattern,
                split_bytes,
                split_secs,
                eng.profile.video.output_width.max(16),
                eng.profile.video.output_height.max(16),
                eng.profile.video.fps_num.max(1),
                eng.profile.video.fps_den.max(1),
                v_kbps,
                a_kbps,
                eng.profile.audio.sample_rate.max(44_100),
                eng.profile.audio.speakers.channels().min(2) as u16,
                rec_encoder_name,
                rec_rate_control,
                rec_cq_level,
                rec_preset,
                rec_tune,
                rec_keyint_sec,
            )
        };

        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed to create recording directory {}: {e}", out_dir.display()))?;

        let (ext, flavor, fragmented_container) = match format_str.to_ascii_lowercase().as_str() {
            "mov" | "hybrid_mov" => ("mov", Some(Mp4Flavor::HybridMov), false),
            "fragmented_mov" | "fmov" => ("mov", Some(Mp4Flavor::HybridMov), true),
            "fragmented_mp4" | "fmp4" => ("mp4", Some(Mp4Flavor::FragmentedMp4), true),
            "flv" => ("flv", None, false),
            _ => ("mp4", Some(Mp4Flavor::HybridMp4), false),
        };

        let stem = if filename_pattern.trim().is_empty() {
            format_obs_filename("%CCYY-%MM-%DD %hh-%mm-%ss")
        } else {
            format_obs_filename(&filename_pattern)
        };
        let out_path = unique_output_path(&out_dir, &stem, ext);

        // On Windows desktop sessions with a live GPU compositor, prefer hardware-accelerated
        // Windows Media Foundation H.264/HEVC (NVENC/QSV/AMF) + AAC recording for both MP4 and
        // MOV containers (Hybrid MP4, Fragmented MP4, Hybrid MOV, Fragmented MOV) so output files
        // are 100% real playable hardware-encoded recordings on a non-blocking background thread.
        let use_mf = cfg!(target_os = "windows")
            && self.compositor.is_some()
            && flavor.is_some()
            && matches!(ext, "mp4" | "mov");

        let mut started_mf = false;
        if use_mf {
            let eff_fps = ((f64::from(fps_num) / f64::from(fps_den)).round() as u32).clamp(1, 480);
            let enc_lower = rec_encoder_name.to_ascii_lowercase();
            let prefer_hevc = enc_lower.contains("hevc") || enc_lower.contains("h265");
            let rc_upper = rec_rate_control.trim().to_ascii_uppercase();
            let quality_mode = matches!(
                rc_upper.as_str(),
                "CQP" | "CRF" | "ICQ" | "LA_ICQ" | "QVBR" | ""
            );
            // Pass the exact OBS CQP level (`rec_cq_level`) straight to NVENC ICodecAPI
            // alongside OBS's preset (`p1`..`p7`) and HQ tuning (`low_latency = false`).
            let cq = rec_cq_level.clamp(1, 51);
            let quality_level = 108u32.saturating_sub(cq).clamp(60, 98);
            let mut quality_vs_speed = match rec_preset.trim().to_ascii_lowercase().as_str() {
                "p1" | "ultrafast" | "superfast" => 0,
                "p2" | "veryfast" => 15,
                "p3" | "faster" | "fast" => 25,
                "p4" | "medium" => 33,
                "p5" | "hq" | "llhq" => 50,
                "p6" | "slow" => 67,
                "p7" | "slower" | "veryslow" | "maxq" => 85,
                _ => 33,
            };
            // High-FPS (>120 FPS) 1080p NVENC hardware encoding requires single-pass fast preset
            // (matching OBS's `p1` + `multipass=disabled` + `lookahead=false`) to sustain locked
            // 240/360 FPS without dropping frames.
            if eff_fps > 120 {
                quality_vs_speed = quality_vs_speed.min(15);
            }
            // In Media Foundation, `CODECAPI_AVEncCommonLowLatency = true` disables multi-frame
            // lookahead and B-frame reordering (`lookahead=false, multipass=disabled, bf=0`),
            // matching OBS NVENC single-pass recording and keeping finalize latency minimal.
            let tune_lower = rec_tune.trim().to_ascii_lowercase();
            let low_latency = eff_fps > 120
                || tune_lower == "ll"
                || tune_lower == "ull"
                || !tune_lower.contains("lookahead");
            // Scale target average bitrate smoothly with resolution and frame rate so high-FPS
            // (120/240 FPS) gameplay stays razor sharp like OBS NVENC CQP (~85 Mbps at 1080p240).
            let pixel_fps_scale = (f64::from(out_w) * f64::from(out_h) * f64::from(eff_fps))
                / (1920.0 * 1080.0 * 60.0);
            let quality_floor_kbps = if quality_mode {
                (35_000.0 * pixel_fps_scale.max(0.5).powf(0.65)).round() as u32
            } else {
                0
            };
            let target_bitrate_bps = video_bitrate_kbps
                .max(quality_floor_kbps)
                .saturating_mul(1000)
                .clamp(6_000_000, 150_000_000);

            let mf_cfg = MfRecorderConfig {
                output_path: out_path.clone(),
                width: out_w,
                height: out_h,
                fps_num: eff_fps,
                fps_den: 1,
                video_bitrate_bps: target_bitrate_bps,
                prefer_hevc,
                quality_mode,
                quality_level,
                explicit_qp: quality_mode.then_some(cq),
                quality_vs_speed,
                low_latency,
                keyint_sec: rec_keyint_sec,
                fragmented: fragmented_container,
                audio_sample_rate: sample_rate,
                audio_channels: channels.max(1),
                audio_bitrate_bps: audio_bitrate_kbps.saturating_mul(1000),
            };
            match MfMp4Recorder::start(mf_cfg) {
                Ok(rec) => {
                    let actual_fps = rec.actual_fps().max(1);
                    self.mf_recorder = Some(rec);
                    self.mf_output_path = Some(out_path.clone());
                    self.mf_video_fps = actual_fps;
                    self.mf_video_frame_idx = 0;
                    self.mf_video_accum_sec = 0.0;
                    self.mf_audio_sample_idx = 0;
                    started_mf = true;
                }
                Err(err) => {
                    warn!(error = %err, "Media Foundation hardware MP4 recorder unavailable; falling back to HybridMp4Muxer");
                }
            }
        }

        if !started_mf {
            self.ensure_encoders();
            let session = if let Some(mp4_flavor) = flavor {
                let mp4_cfg = self.build_mp4_config(mp4_flavor, split_bytes, split_secs);
                RecordingSession::start_mp4(&out_path, mp4_cfg)
                    .map_err(|e| format!("Failed to start MP4 recording: {e}"))?
            } else {
                RecordingSession::start_flv(&out_path, true, true)
                    .map_err(|e| format!("Failed to start FLV recording: {e}"))?
            };
            self.recording_session = Some(session);
        }

        // Drain any stale pre-recording audio ring backlog so audio starts cleanly at t = 0.000s.
        for session in self.audio_captures.values_mut() {
            self.capture_chunks_scratch.clear();
            let _ = session.drain_chunks(&mut self.capture_chunks_scratch);
            self.capture_chunks_scratch.clear();
        }
        self.audio_mixer.clear_buffered_audio();
        self.audio_tick_accum_sec = 0.0;

        self.recording_timer.start();

        {
            let mut eng = self.engine.write();
            eng.recording = true;
            eng.recording_paused = false;
            eng.telemetry.record.name = format!("Recording ({})", ext.to_uppercase());
            eng.telemetry.record.active = true;
            eng.telemetry.record.paused = false;
            eng.telemetry.record.active_duration_secs = 0;
            eng.telemetry.record.total_frames = 0;
            eng.telemetry.record.total_bytes = 0;
            eng.events.publish(EngineEvent::RecordStateChanged {
                active: true,
                paused: false,
                output_path: Some(out_path.display().to_string()),
            });
        }

        info!(path = %out_path.display(), hardware_mf = started_mf, "started recording session");
        Ok(out_path)
    }

    /// Returns `true` while a stopped hardware Media Foundation recording is finishing its
    /// background MP4 `moov` atom finalization without blocking the UI.
    #[must_use]
    pub fn is_finalizing_recording(&self) -> bool {
        !self.mf_finalizers.is_empty() || !self.replay_savers.is_empty()
    }

    /// Takes the next status toast emitted by a completed background recording finalizer, if any.
    pub fn take_finalized_status(&mut self) -> Option<String> {
        self.poll_finalizing_recordings();
        if self.finalized_status_queue.is_empty() {
            None
        } else {
            Some(self.finalized_status_queue.remove(0))
        }
    }

    /// Polls any in-flight background MP4 finalizers and optional auto-compress clip jobs
    /// without blocking the UI or video thread.
    pub fn poll_finalizing_recordings(&mut self) {
        if !self.mf_finalizers.is_empty() {
            let finalizers = std::mem::take(&mut self.mf_finalizers);
            let mut still_running = Vec::new();
            for mut fin in finalizers {
                match fin.done_rx.try_recv() {
                    Ok(result) => {
                        if let Some(handle) = fin.worker.take() {
                            let _ = handle.join();
                        }
                        self.handle_finalizer_result(fin.output_path, fin.frames_encoded, result);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        still_running.push(fin);
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if let Some(handle) = fin.worker.take() {
                            let _ = handle.join();
                        }
                    }
                }
            }
            self.mf_finalizers = still_running;
        }

        if !self.replay_savers.is_empty() {
            let savers = std::mem::take(&mut self.replay_savers);
            let mut still_saving = Vec::new();
            for mut saver in savers {
                if let Some(res) = saver.job.try_take_result() {
                    self.handle_replay_save_result(
                        saver.output_path,
                        saver.auto_compress,
                        saver.target_mb,
                        res,
                    );
                } else {
                    still_saving.push(saver);
                }
            }
            self.replay_savers = still_saving;
        }

        if !self.auto_compress_jobs.is_empty() {
            let jobs = std::mem::take(&mut self.auto_compress_jobs);
            let mut still_compressing = Vec::new();
            for mut job in jobs {
                if let Some(res) = job.try_take_result() {
                    match res {
                        Ok(done) => {
                            let in_mb = done.input_bytes as f64 / BYTES_PER_TARGET_MB;
                            let out_mb = done.output_bytes as f64 / BYTES_PER_TARGET_MB;
                            info!(
                                output = %done.output_path.display(),
                                input_bytes = done.input_bytes,
                                output_bytes = done.output_bytes,
                                backend = %done.backend,
                                "auto-compressed saved replay clip"
                            );
                            self.finalized_status_queue.push(format!(
                                "Auto-compressed clip: {} ({:.1} MB -> {:.1} MB)",
                                done.output_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("clip.mp4"),
                                in_mb,
                                out_mb
                            ));
                        }
                        Err(err) => {
                            warn!(error = %err, "auto-compress replay clip failed");
                            self.finalized_status_queue
                                .push(format!("Clip auto-compress error: {err}"));
                        }
                    }
                } else {
                    still_compressing.push(job);
                }
            }
            self.auto_compress_jobs = still_compressing;
        }
    }

    /// Waits cleanly for all background MP4 finalizers to finish writing their `moov` boxes
    /// (called during graceful application shutdown so exiting right after Stop never corrupts files).
    pub fn wait_for_finalizing_recordings(&mut self) {
        let finalizers = std::mem::take(&mut self.mf_finalizers);
        for mut fin in finalizers {
            if let Ok(result) = fin.done_rx.recv() {
                self.handle_finalizer_result(fin.output_path, fin.frames_encoded, result);
            }
            if let Some(handle) = fin.worker.take() {
                let _ = handle.join();
            }
        }
        let savers = std::mem::take(&mut self.replay_savers);
        for saver in savers {
            let res = saver.job.wait();
            self.handle_replay_save_result(
                saver.output_path,
                saver.auto_compress,
                saver.target_mb,
                res,
            );
        }
    }

    fn handle_replay_save_result(
        &mut self,
        fallback_path: PathBuf,
        auto_compress: bool,
        target_mb: u32,
        result: Result<(PathBuf, u64), String>,
    ) {
        match result {
            Ok((saved_path, size_bytes)) => {
                let path_str = saved_path.display().to_string();
                self.engine
                    .read()
                    .events
                    .publish(EngineEvent::ReplayBufferSaved {
                        saved_path: path_str.clone(),
                    });
                info!(path = %path_str, bytes = size_bytes, "saved replay buffer clip");
                self.finalized_status_queue.push(format!(
                    "Saved replay clip: {} ({:.1} MB)",
                    saved_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("replay.mp4"),
                    size_bytes as f64 / (1024.0 * 1024.0)
                ));

                if auto_compress {
                    let target_bytes =
                        (f64::from(target_mb) * BYTES_PER_TARGET_MB).round() as u64;
                    if size_bytes > target_bytes {
                        let dst = default_compressed_clip_path(&saved_path, f64::from(target_mb));
                        let cfg = ClipCompressionConfig {
                            input_path: saved_path,
                            output_path: dst,
                            target_size_mb: f64::from(target_mb),
                            resolution_cap: ClipResolutionCap::Auto,
                            fps_cap: ClipFpsCap::Auto,
                            force_reencode_if_already_under: false,
                        };
                        match ClipCompressorJob::start(cfg) {
                            Ok(job) => {
                                self.auto_compress_jobs.push(job);
                                self.finalized_status_queue.push(format!(
                                    "Auto-compressing replay clip under {target_mb} MB in background..."
                                ));
                            }
                            Err(err) => {
                                warn!(error = %err, "failed to start replay clip auto-compression");
                            }
                        }
                    }
                }
            }
            Err(err) => {
                warn!(
                    path = %fallback_path.display(),
                    error = %err,
                    "background replay clip save failed"
                );
                self.finalized_status_queue
                    .push(format!("Failed to save replay clip: {err}"));
            }
        }
    }

    fn handle_finalizer_result(
        &mut self,
        fallback_path: PathBuf,
        frames_encoded: u64,
        result: Result<(PathBuf, u64), String>,
    ) {
        match result {
            Ok((out_path, size_bytes)) => {
                let path_str = out_path.display().to_string();
                info!(
                    path = %path_str,
                    frames = frames_encoded,
                    bytes = size_bytes,
                    "finalized hardware Media Foundation recording session"
                );
                self.finalized_status_queue.push(format!(
                    "Saved recording: {} ({} frames, {:.1} MB)",
                    path_str,
                    frames_encoded,
                    size_bytes as f64 / (1024.0 * 1024.0)
                ));
            }
            Err(err) => {
                warn!(
                    path = %fallback_path.display(),
                    error = %err,
                    "hardware Media Foundation recording finalization failed"
                );
                self.finalized_status_queue
                    .push(format!("Recording finalize error: {err}"));
            }
        }
    }

    /// Stops the active recording session immediately without blocking the UI or video thread.
    ///
    /// For hardware Media Foundation recordings, moves encoder flush and MP4 `moov` atom
    /// finalization onto a dedicated background thread (`"robs-mf-finalize"`) so stopping even
    /// long high-FPS recordings has zero UI freeze.
    ///
    /// # Errors
    ///
    /// Returns an error string if no recording is active or finalizing a synchronous container fails.
    pub fn stop_recording(&mut self) -> Result<String, String> {
        if let Some(mf) = self.mf_recorder.take() {
            if let Some(compositor) = &mut self.compositor {
                compositor.reset_async_readback();
            }
            self.mf_nv12_pool.clear();
            let stats_before = mf.stats();
            let out_path = self
                .mf_output_path
                .take()
                .unwrap_or_else(|| PathBuf::from("recording.mp4"));
            let path_str = out_path.display().to_string();
            self.recording_timer.stop();

            // Immediately transition engine state so the UI and video thread stop pushing frames
            // and never block waiting on `IMFSinkWriter::Finalize()`.
            {
                let mut eng = self.engine.write();
                eng.recording = false;
                eng.recording_paused = false;
                eng.telemetry.record.active = false;
                eng.telemetry.record.paused = false;
                eng.events.publish(EngineEvent::RecordStateChanged {
                    active: false,
                    paused: false,
                    output_path: Some(path_str.clone()),
                });
            }

            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let worker = thread::Builder::new()
                .name("robs-mf-finalize".to_owned())
                .spawn(move || {
                    let res = mf.stop().map(|final_path| {
                        let size_bytes = fs::metadata(&final_path).map_or(0, |m| m.len());
                        (final_path, size_bytes)
                    });
                    let _ = done_tx.send(res);
                })
                .ok();

            if worker.is_some() {
                self.mf_finalizers.push(FinalizingRecording {
                    output_path: out_path,
                    frames_encoded: stats_before.frames_encoded,
                    done_rx,
                    worker,
                });
                info!(
                    path = %path_str,
                    frames = stats_before.frames_encoded,
                    "stopped hardware Media Foundation recording; finalizing MP4 in background"
                );
                return Ok(format!(
                    "Stopping recording: {} ({} frames)...",
                    path_str, stats_before.frames_encoded
                ));
            }

            // Extremely rare fallback if OS thread creation fails.
            let size_bytes = fs::metadata(&out_path).map_or(0, |m| m.len());
            return Ok(format!(
                "Saved recording: {} ({} frames, {:.1} MB)",
                path_str,
                stats_before.frames_encoded,
                size_bytes as f64 / (1024.0 * 1024.0)
            ));
        }

        let Some(mut session) = self.recording_session.take() else {
            return Err("No active recording".to_owned());
        };

        // Flush any delayed packets from video and audio encoders.
        if let Some(video_enc) = &mut self.video_encoder {
            if let Ok(pkts) = video_enc.flush() {
                for pkt in pkts {
                    let _ = session.push_packet(pkt);
                }
            }
        }
        if let Some(audio_enc) = &mut self.audio_encoder {
            if let Ok(pkts) = audio_enc.flush() {
                for pkt in pkts {
                    let _ = session.push_packet(pkt);
                }
            }
        }

        self.recording_timer.stop();

        let summary = session
            .stop()
            .map_err(|e| format!("Failed to finalize recording: {e}"))?;

        let path_str = summary.output_path.display().to_string();
        {
            let mut eng = self.engine.write();
            eng.recording = false;
            eng.recording_paused = false;
            eng.telemetry.record.active = false;
            eng.telemetry.record.paused = false;
            eng.events.publish(EngineEvent::RecordStateChanged {
                active: false,
                paused: false,
                output_path: Some(path_str.clone()),
            });
        }

        info!(
            path = %path_str,
            frames = summary.total_frames,
            bytes = summary.total_bytes,
            "stopped recording session"
        );
        Ok(format!(
            "Saved recording: {} ({} frames)",
            path_str, summary.total_frames
        ))
    }

    /// Toggles pause/resume on the active recording session without introducing timer drift.
    pub fn toggle_pause_recording(&mut self) {
        if let Some(mf) = &self.mf_recorder {
            let now_paused = if mf.is_paused() {
                mf.set_paused(false);
                self.recording_timer.resume();
                false
            } else {
                mf.set_paused(true);
                self.recording_timer.pause();
                true
            };
            let output_path = self
                .mf_output_path
                .as_ref()
                .map(|p| p.display().to_string());
            let mut eng = self.engine.write();
            eng.recording_paused = now_paused;
            eng.telemetry.record.paused = now_paused;
            eng.events.publish(EngineEvent::RecordStateChanged {
                active: true,
                paused: now_paused,
                output_path,
            });
            return;
        }

        let Some(session) = &mut self.recording_session else {
            return;
        };

        let now_paused = if session.is_paused() {
            session.resume();
            self.recording_timer.resume();
            false
        } else {
            session.pause();
            self.recording_timer.pause();
            true
        };

        let output_path = Some(session.output_path().display().to_string());
        let mut eng = self.engine.write();
        eng.recording_paused = now_paused;
        eng.telemetry.record.paused = now_paused;
        eng.events.publish(EngineEvent::RecordStateChanged {
            active: true,
            paused: now_paused,
            output_path,
        });
    }

    /// Starts or stops the embedded local-only MCP (Model Context Protocol) HTTP server
    /// (`http://127.0.0.1:4456/mcp`) protected by a freshly generated 256-bit Bearer token.
    ///
    /// # Errors
    ///
    /// Returns an error string if binding the local TCP port fails.
    pub fn toggle_mcp_server(&mut self) -> Result<bool, String> {
        if let Some(handle) = self.mcp_handle.take() {
            self.tokio_rt.block_on(handle.shutdown());
            self.mcp_running = false;
            self.mcp_addr = None;
            self.mcp_token = None;
            info!("stopped embedded MCP HTTP server");
            return Ok(false);
        }

        let engine_arc = Arc::clone(&self.engine);
        let handle = self
            .tokio_rt
            .block_on(start_mcp_server(engine_arc, McpServerConfig::default()))?;
        let bound = handle.local_addr().to_string();
        let token = handle.auth_token().to_owned();
        self.mcp_handle = Some(handle);
        self.mcp_running = true;
        self.mcp_addr = Some(bound.clone());
        self.mcp_token = Some(token);
        info!(addr = %bound, "started authenticated embedded MCP HTTP server");
        Ok(true)
    }

    /// Executes any pending [`McpRuntimeCommand`]s queued by remote AI MCP tool calls.
    fn process_mcp_commands(&mut self) {
        let cmds = match &self.mcp_handle {
            Some(handle) => handle.drain_commands(),
            None => return,
        };
        for cmd in cmds {
            match cmd {
                McpRuntimeCommand::StartRecording => {
                    let _ = self.start_recording();
                }
                McpRuntimeCommand::StopRecording => {
                    let _ = self.stop_recording();
                }
                McpRuntimeCommand::PauseRecording => {
                    let is_rec_unpaused = {
                        let eng = self.engine.read();
                        eng.recording && !eng.recording_paused
                    };
                    if is_rec_unpaused {
                        self.toggle_pause_recording();
                    }
                }
                McpRuntimeCommand::ResumeRecording => {
                    let is_paused = {
                        let eng = self.engine.read();
                        eng.recording && eng.recording_paused
                    };
                    if is_paused {
                        self.toggle_pause_recording();
                    }
                }
                McpRuntimeCommand::StartStreaming => {
                    let _ = self.start_streaming();
                }
                McpRuntimeCommand::StopStreaming => {
                    self.stop_streaming();
                }
                McpRuntimeCommand::StartReplayBuffer => {
                    if !self.engine.read().replay_buffer_active {
                        self.toggle_replay_buffer();
                    }
                }
                McpRuntimeCommand::StopReplayBuffer => {
                    if self.engine.read().replay_buffer_active {
                        self.toggle_replay_buffer();
                    }
                }
                McpRuntimeCommand::SaveReplayBuffer => {
                    let _ = self.save_replay_buffer();
                }
                McpRuntimeCommand::TakeScreenshot => {
                    let _ = self.save_preview_screenshot();
                }
                McpRuntimeCommand::SaveConfig => {
                    let _ = self.save_all();
                }
                McpRuntimeCommand::RebuildRuntimes => {
                    self.rebuild_all_runtimes();
                }
                McpRuntimeCommand::SyncSourceAudio(id) => {
                    self.sync_source_audio(id);
                }
                McpRuntimeCommand::SyncSourceFilters(id) => {
                    self.sync_source_filters(id);
                }
                McpRuntimeCommand::ReloadSource(id) => {
                    self.sync_source_settings(id);
                }
            }
        }
    }

    /// Validates the configured streaming service and stream key, activates streaming state,
    /// and starts the drift-free streaming timer.
    ///
    /// # Errors
    ///
    /// Returns a descriptive error string if streaming is already active, the ingest server
    /// cannot be resolved, or the stream key is blank.
    pub fn start_streaming(&mut self) -> Result<(), String> {
        let (service_name, server_url) = {
            let eng = self.engine.read();
            if eng.streaming {
                return Err("Streaming is already active".to_owned());
            }

            let stream = &eng.profile.stream;
            let resolved_server = if !stream.server.trim().is_empty() {
                stream.server.trim().to_owned()
            } else {
                let registry = ServiceRegistry::new();
                registry
                    .find(&stream.service)
                    .and_then(|svc| svc.servers.first())
                    .map(|srv| srv.url.clone())
                    .unwrap_or_default()
            };

            if resolved_server.is_empty() {
                return Err(
                    "Stream server URL is empty. Configure a service or server in Settings -> Stream."
                        .to_owned(),
                );
            }
            if stream.stream_key.trim().is_empty() {
                return Err(
                    "Stream key is empty. Enter a stream key in Settings -> Stream.".to_owned(),
                );
            }

            (stream.service.clone(), resolved_server)
        };

        self.streaming_timer.start();
        {
            let mut eng = self.engine.write();
            eng.streaming = true;
            eng.telemetry.stream.name = format!("{service_name} ({server_url})");
            eng.telemetry.stream.active = true;
            eng.telemetry.stream.reconnecting = false;
            eng.telemetry.stream.dropped_frames = 0;
            eng.telemetry.stream.total_frames = 0;
            eng.telemetry.stream.total_bytes = 0;
            eng.telemetry.stream.active_duration_secs = 0;
            eng.events.publish(EngineEvent::StreamStateChanged {
                active: true,
                state_str: "OBS_WEBSOCKET_OUTPUT_STARTED".to_owned(),
            });
        }

        info!(service = %service_name, server = %server_url, "started streaming output");

        // Honor OBS global stream-linked automation settings.
        let (record_when_streaming, replay_while_streaming, already_recording, already_replay) = {
            let eng = self.engine.read();
            (
                eng.global.record_when_streaming,
                eng.global.replay_buffer_while_streaming,
                eng.recording,
                eng.replay_buffer_active,
            )
        };
        if record_when_streaming && !already_recording {
            if let Err(err) = self.start_recording() {
                warn!(error = %err, "auto-start recording with stream failed");
            }
        }
        if replay_while_streaming && !already_replay {
            self.toggle_replay_buffer();
        }

        Ok(())
    }

    /// Stops live streaming output and halts the drift-free streaming timer.
    pub fn stop_streaming(&mut self) {
        self.streaming_timer.stop();
        let (
            record_when_streaming,
            keep_rec,
            replay_while_streaming,
            keep_replay,
            is_recording,
            is_replay,
        ) = {
            let mut eng = self.engine.write();
            if !eng.streaming {
                return;
            }
            eng.streaming = false;
            eng.telemetry.stream.active = false;
            eng.telemetry.stream.reconnecting = false;
            eng.events.publish(EngineEvent::StreamStateChanged {
                active: false,
                state_str: "OBS_WEBSOCKET_OUTPUT_STOPPED".to_owned(),
            });
            info!("stopped streaming output");
            (
                eng.global.record_when_streaming,
                eng.global.keep_recording_when_stream_stops,
                eng.global.replay_buffer_while_streaming,
                eng.global.keep_replay_buffer_stream_stops,
                eng.recording,
                eng.replay_buffer_active,
            )
        };

        if record_when_streaming && !keep_rec && is_recording {
            if let Err(err) = self.stop_recording() {
                warn!(error = %err, "auto-stop recording on stream stop failed");
            }
        }
        if replay_while_streaming && !keep_replay && is_replay {
            self.toggle_replay_buffer();
        }
    }

    /// Toggles live streaming output on or off, honoring `global.record_when_streaming`,
    /// `global.keep_recording_when_stream_stops`, `global.replay_buffer_while_streaming`,
    /// and `global.keep_replay_buffer_stream_stops`.
    ///
    /// Returns `Ok(true)` if streaming is now active or `Ok(false)` if streaming was stopped.
    ///
    /// # Errors
    ///
    /// Propagates stream configuration validation errors when starting a stream.
    pub fn toggle_streaming(&mut self) -> Result<bool, String> {
        if self.engine.read().streaming {
            self.stop_streaming();
            Ok(false)
        } else {
            self.start_streaming()?;
            Ok(true)
        }
    }

    /// Toggles the hardware-accelerated rolling Replay Buffer on or off.
    pub fn toggle_replay_buffer(&mut self) {
        let (now_active, secs, max_mb, mf_cfg_opt) = {
            let mut eng = self.engine.write();
            eng.replay_buffer_active = !eng.replay_buffer_active;
            let active = eng.replay_buffer_active;
            eng.events
                .publish(EngineEvent::ReplayBufferStateChanged { active });
            let (secs, max_mb) = match eng.profile.output_mode {
                OutputMode::Simple => (
                    eng.profile.simple_output.replay_buffer_secs,
                    eng.profile.simple_output.replay_buffer_max_mb,
                ),
                OutputMode::Advanced => (
                    eng.profile.advanced_output.replay_buffer_secs,
                    eng.profile.advanced_output.replay_buffer_max_mb,
                ),
            };
            let mf_cfg = if active && cfg!(target_os = "windows") && self.compositor.is_some() {
                Some(build_mf_recorder_config_from_profile(&eng.profile, PathBuf::from("replay.mp4"), false))
            } else {
                None
            };
            (active, secs.max(2), max_mb, mf_cfg)
        };

        if now_active {
            self.mf_replay = None;
            self.mf_replay_timer.stop();
            self.replay_buffer.clear();
            self.replay_buffer.set_config(ReplayBufferConfig {
                max_time_secs: secs,
                max_size_mb: max_mb,
            });
            self.replay_buffer_bytes = 0;

            let mut started_hw_replay = false;
            let has_active_recording =
                self.mf_recorder.is_some() || self.recording_session.is_some();
            if !has_active_recording {
                // Drain any stale pre-replay audio ring backlog so desktop/game audio and mic
                // both start cleanly aligned at t = 0.000s inside the Replay Buffer.
                for session in self.audio_captures.values_mut() {
                    self.capture_chunks_scratch.clear();
                    let _ = session.drain_chunks(&mut self.capture_chunks_scratch);
                    self.capture_chunks_scratch.clear();
                }
                self.audio_mixer.clear_buffered_audio();
                self.audio_tick_accum_sec = 0.0;
            }
            if let Some(mf_cfg) = mf_cfg_opt {
                match MfReplayBuffer::start(MfReplayConfig {
                    recorder: mf_cfg,
                    max_time_secs: secs,
                    max_size_mb: max_mb,
                }) {
                    Ok(buf) => {
                        let fps = buf.actual_fps().max(1);
                        self.mf_replay = Some(buf);
                        self.mf_replay_video_fps = fps;
                        self.mf_replay_frame_idx = 0;
                        self.mf_replay_accum_sec = 0.0;
                        self.mf_replay_audio_sample_idx = 0;
                        self.mf_replay_timer.start();
                        started_hw_replay = true;
                        info!(fps, max_time_secs = secs, max_size_mb = max_mb, "started hardware MF Replay Buffer");
                    }
                    Err(err) => {
                        warn!(error = %err, "hardware MF Replay Buffer unavailable; falling back to software Replay Buffer");
                    }
                }
            }

            if !started_hw_replay {
                if self.recording_session.is_none() {
                    self.video_encoder = None;
                    self.audio_encoder = None;
                    self.video_frame_pts = 0;
                    self.audio_sample_pts = 0;
                }
                self.ensure_encoders();
            }
        } else {
            self.mf_replay = None;
            self.mf_replay_timer.stop();
            self.replay_buffer.clear();
            self.replay_buffer_bytes = 0;
        }
    }

    /// Writes the currently buffered Replay Buffer window to a finalized MP4 clip.
    ///
    /// # Errors
    ///
    /// Returns an error string if the replay buffer is inactive, empty, or writing fails.
    pub fn save_replay_buffer(&mut self) -> Result<PathBuf, String> {
        let (active, out_dir, prefix, suffix, filename_pattern, auto_compress, target_mb) = {
            let eng = self.engine.read();
            let (prefix, suffix) = match eng.profile.output_mode {
                OutputMode::Simple => (
                    eng.profile.simple_output.replay_buffer_prefix.clone(),
                    eng.profile.simple_output.replay_buffer_suffix.clone(),
                ),
                OutputMode::Advanced => (
                    eng.profile.advanced_output.replay_buffer_prefix.clone(),
                    eng.profile.advanced_output.replay_buffer_suffix.clone(),
                ),
            };
            (
                eng.replay_buffer_active,
                resolve_recording_dir(&eng.profile, &self.config_dir),
                prefix,
                suffix,
                eng.profile.advanced_output.filename_formatting.clone(),
                eng.global.auto_compress_replay_clips,
                eng.global.clip_compress_target_mb.clamp(1, 2000),
            )
        };

        if !active {
            return Err("Replay Buffer is not active".to_owned());
        }
        let is_empty = match &self.mf_replay {
            Some(rep) => rep.is_empty(),
            None => self.replay_buffer.is_empty(),
        };
        if is_empty {
            return Err("Replay Buffer has no buffered frames yet".to_owned());
        }

        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed to create replay directory {}: {e}", out_dir.display()))?;

        let time_stem = if filename_pattern.trim().is_empty() {
            format_obs_filename("%CCYY-%MM-%DD %hh-%mm-%ss")
        } else {
            format_obs_filename(&filename_pattern)
        };
        let pfx = prefix.trim();
        let sfx = suffix.trim();
        let stem = match (pfx.is_empty(), sfx.is_empty()) {
            (false, false) => format!("{pfx} {time_stem} {sfx}"),
            (false, true) => format!("{pfx} {time_stem}"),
            (true, false) => format!("{time_stem} {sfx}"),
            (true, true) => format!("Replay {time_stem}"),
        };
        let path = unique_output_path(&out_dir, &stem, "mp4");

        if let Some(mf_rep) = &mut self.mf_replay {
            // Non-blocking background save (< 1 ms on UI thread, zero UI freeze!).
            let job = mf_rep
                .save_to_mp4_async(&path)
                .map_err(|e| format!("Failed to save replay clip: {e}"))?;
            self.replay_savers.push(SavingReplayClip {
                output_path: path.clone(),
                auto_compress,
                target_mb,
                job,
            });
            info!(
                path = %path.display(),
                "dispatched background replay buffer clip save"
            );
            return Ok(path);
        }

        let mp4_cfg = self.build_mp4_config(Mp4Flavor::HybridMp4, None, None);
        self.replay_buffer
            .save_to_mp4(&path, mp4_cfg)
            .map_err(|e| format!("Failed to save replay clip: {e}"))?;

        self.engine.read().events.publish(EngineEvent::ReplayBufferSaved {
            saved_path: path.display().to_string(),
        });
        info!(path = %path.display(), "saved replay buffer clip");

        if auto_compress {
            let target_bytes = (f64::from(target_mb) * BYTES_PER_TARGET_MB).round() as u64;
            let file_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if file_bytes > target_bytes {
                let dst = default_compressed_clip_path(&path, f64::from(target_mb));
                let cfg = ClipCompressionConfig {
                    input_path: path.clone(),
                    output_path: dst,
                    target_size_mb: f64::from(target_mb),
                    resolution_cap: ClipResolutionCap::Auto,
                    fps_cap: ClipFpsCap::Auto,
                    force_reencode_if_already_under: false,
                };
                match ClipCompressorJob::start(cfg) {
                    Ok(job) => {
                        self.auto_compress_jobs.push(job);
                        self.finalized_status_queue.push(format!(
                            "Auto-compressing replay clip under {target_mb} MB in background..."
                        ));
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to start replay clip auto-compression");
                    }
                }
            }
        }

        Ok(path)
    }

    /// Returns the most recently modified video file inside [`Self::recordings_dir`], if any.
    #[must_use]
    pub fn latest_recording_file(&self) -> Option<PathBuf> {
        let dir = self.recordings_dir();
        let entries = fs::read_dir(&dir).ok()?;
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_video = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "mp4" | "mov" | "mkv" | "flv" | "avi" | "wmv" | "webm" | "ts"
                    )
                });
            if !is_video {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(best, _)| modified > *best) {
                newest = Some((modified, path));
            }
        }
        newest.map(|(_, path)| path)
    }

    /// Toggles the Virtual Camera output state flag on the engine.
    pub fn toggle_virtual_camera(&mut self) {
        let mut eng = self.engine.write();
        eng.virtual_cam_active = !eng.virtual_cam_active;
        let active = eng.virtual_cam_active;
        eng.events.publish(EngineEvent::CustomEvent {
            data: serde_json::json!({
                "event": "VirtualcamStateChanged",
                "outputActive": active,
            }),
        });
    }

    /// Starts or stops the real embedded `robs-websocket` OBS WebSocket v5 server on the
    /// internal Tokio runtime.
    ///
    /// Returns `Ok(true)` when started and `Ok(false)` when stopped.
    ///
    /// # Errors
    ///
    /// Returns an error string if binding the TCP listener fails.
    pub fn toggle_websocket_server(&mut self) -> Result<bool, String> {
        if let Some(handle) = self.ws_handle.take() {
            self.tokio_rt.block_on(handle.shutdown());
            self.websocket_running = false;
            self.websocket_addr = None;
            self.engine.write().profile.websocket.enabled = false;
            info!("stopped embedded OBS WebSocket v5 server");
            return Ok(false);
        }

        let ws_cfg = {
            let eng = self.engine.read();
            let cfg = &eng.profile.websocket;
            let bind_addr = if cfg.bind_address.trim().is_empty() {
                "127.0.0.1".to_owned()
            } else {
                cfg.bind_address.trim().to_owned()
            };
            let password = if cfg.auth_enabled {
                if cfg.password.trim().is_empty() {
                    return Err(
                        "WebSocket authentication is enabled but no Server Password is set. Configure a password in Settings -> Advanced -> WebSocket first.".to_owned(),
                    );
                }
                Some(cfg.password.clone())
            } else {
                None
            };
            WsServerConfig {
                bind_addr,
                port: cfg.port,
                password,
            }
        };

        let engine_arc = Arc::clone(&self.engine);
        let handle = self
            .tokio_rt
            .block_on(start_server(engine_arc, ws_cfg))
            .map_err(|e| format!("Failed to start WebSocket server: {e}"))?;

        let bound_addr = handle.local_addr().to_string();
        self.ws_handle = Some(handle);
        self.websocket_running = true;
        self.websocket_addr = Some(bound_addr.clone());
        self.engine.write().profile.websocket.enabled = true;
        info!(addr = %bound_addr, "started embedded OBS WebSocket v5 server");
        Ok(true)
    }

    /// Enumerates available capture targets of `kind` from the active platform capture backend.
    #[must_use]
    pub fn list_capture_targets(&self, kind: CaptureKind) -> Vec<CaptureTarget> {
        self.capture_backend
            .enumerator()
            .list_targets(kind)
            .unwrap_or_default()
    }

    /// Atomically saves `global.toml`, the active profile TOML, and the active scene
    /// collection JSON inside [`Self::config_dir`].
    ///
    /// Always synchronizes `global.active_profile` and `global.active_collection` with the
    /// active profile/collection names so subsequent restarts load the exact saved state.
    ///
    /// # Errors
    ///
    /// Returns an error string if directory creation or atomic writes fail.
    pub fn save_all(&self) -> Result<(), String> {
        // Snapshot configs under a brief lock (aligning active_profile/active_collection if
        // needed) and release BEFORE running blocking `sync_all()` disk flushes.
        let (mut global_snap, profile_snap, collection_snap) = {
            let eng = self.engine.read();
            (
                eng.global.clone(),
                eng.profile.clone(),
                eng.collection.clone(),
            )
        };
        if !profile_snap.name.trim().is_empty()
            && global_snap.active_profile != profile_snap.name
        {
            global_snap.active_profile = profile_snap.name.clone();
            self.engine.write().global.active_profile = profile_snap.name.clone();
        }
        if !collection_snap.name.trim().is_empty()
            && global_snap.active_collection != collection_snap.name
        {
            global_snap.active_collection = collection_snap.name.clone();
            self.engine.write().global.active_collection = collection_snap.name.clone();
        }

        save_config_snapshots(&self.config_dir, &global_snap, &profile_snap, &collection_snap)
    }

    /// Computes a lightweight content fingerprint of `(global, profile, collection)` for
    /// debounced background auto-saving so changes survive sudden reboots or crashes.
    #[must_use]
    pub fn config_state_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let eng = self.engine.read();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        if let Ok(g) = serde_json::to_vec(&eng.global) {
            g.hash(&mut h);
        }
        if let Ok(p) = serde_json::to_vec(&eng.profile) {
            p.hash(&mut h);
        }
        if let Ok(c) = serde_json::to_vec(&eng.collection) {
            c.hash(&mut h);
        }
        h.finish()
    }

    /// Spawns a non-blocking background atomic save of the current configuration snapshot so
    /// UI and 240 FPS video threads never stall on `FlushFileBuffers`.
    pub fn save_all_async(&self) {
        let (mut global_snap, profile_snap, collection_snap) = {
            let eng = self.engine.read();
            (
                eng.global.clone(),
                eng.profile.clone(),
                eng.collection.clone(),
            )
        };
        if !profile_snap.name.trim().is_empty()
            && global_snap.active_profile != profile_snap.name
        {
            global_snap.active_profile = profile_snap.name.clone();
            self.engine.write().global.active_profile = profile_snap.name.clone();
        }
        if !collection_snap.name.trim().is_empty()
            && global_snap.active_collection != collection_snap.name
        {
            global_snap.active_collection = collection_snap.name.clone();
            self.engine.write().global.active_collection = collection_snap.name.clone();
        }
        let dir = self.config_dir.clone();
        let _ = thread::Builder::new()
            .name("robs-autosave".to_owned())
            .spawn(move || {
                if let Err(err) =
                    save_config_snapshots(&dir, &global_snap, &profile_snap, &collection_snap)
                {
                    warn!(error = %err, "background config auto-save failed");
                }
            });
    }

    /// Executes a non-destructive legacy OBS Studio migration from `obs_root` into
    /// [`Self::config_dir`] without copying streaming or WebSocket credentials, loads the first
    /// migrated profile and scene collection into the live [`StudioEngine`], and rebuilds all
    /// source runtimes and audio channels.
    ///
    /// # Errors
    ///
    /// Returns an error string if [`ObsMigrator::migrate`] fails.
    pub fn run_obs_migration(&mut self, obs_root: &Path) -> Result<MigrationReport, String> {
        self.run_obs_migration_with_secrets(obs_root, false)
    }

    /// Executes a non-destructive legacy OBS Studio migration from `obs_root` into
    /// [`Self::config_dir`], optionally copying streaming/WebSocket secrets when `import_secrets`
    /// is explicitly enabled by the user.
    ///
    /// # Errors
    ///
    /// Returns an error string if [`ObsMigrator::migrate`] fails.
    pub fn run_obs_migration_with_secrets(
        &mut self,
        obs_root: &Path,
        import_secrets: bool,
    ) -> Result<MigrationReport, String> {
        let options = MigrationOptions {
            obs_config_root: obs_root.to_path_buf(),
            robs_config_root: self.config_dir.clone(),
            import_global: true,
            import_profiles: true,
            import_collections: true,
            overwrite_existing: true,
            import_secrets,
        };

        let report = ObsMigrator::migrate(&options)
            .map_err(|e| format!("OBS migration failed: {e}"))?;

        {
            let mut eng = self.engine.write();
            let _ = load_persisted_engine_state(&self.config_dir, &mut eng);
        }

        self.rebuild_all_runtimes();
        self.auto_migrated_report = Some(report.clone());
        Ok(report)
    }

    /// Returns the drift-free active recording duration formatted as `HH:MM:SS`.
    #[must_use]
    pub fn recording_elapsed_hms(&self) -> String {
        self.recording_timer.format_hms()
    }

    /// Returns the drift-free active streaming duration formatted as `HH:MM:SS`.
    #[must_use]
    pub fn streaming_elapsed_hms(&self) -> String {
        self.streaming_timer.format_hms()
    }

    /// Resets rolling frame timing statistics and cumulative lag/drop counters.
    pub fn reset_stats(&mut self) {
        self.frame_stats.reset();
        let mut eng = self.engine.write();
        eng.telemetry.active_fps = 0.0;
        eng.telemetry.average_frame_time_ms = 0.0;
        eng.telemetry.render_missed_frames = 0;
        eng.telemetry.render_total_frames = 0;
        eng.telemetry.encode_skipped_frames = 0;
        eng.telemetry.encode_total_frames = 0;
        eng.telemetry.stream.dropped_frames = 0;
        eng.telemetry.record.dropped_frames = 0;
    }

    // -------------------------------------------------------------------------
    // Media & Slideshow Transport Helpers
    // -------------------------------------------------------------------------

    /// Starts or resumes playback on a media or slideshow source runtime.
    pub fn media_play(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_play();
            self.upload_runtime_frame_now(id);
        }
    }

    /// Pauses playback on a media or slideshow source runtime.
    pub fn media_pause(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_pause();
        }
    }

    /// Rewinds and restarts playback from the beginning on a media or slideshow source runtime.
    pub fn media_restart(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_restart();
            self.upload_runtime_frame_now(id);
        }
    }

    /// Stops playback and resets the cursor on a media or slideshow source runtime.
    pub fn media_stop(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_stop();
            self.upload_runtime_frame_now(id);
        }
    }

    /// Seeks media playback to `position_ms` milliseconds on a media source runtime.
    pub fn media_seek_ms(&mut self, id: SourceId, position_ms: u64) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_seek_ms(position_ms);
            self.upload_runtime_frame_now(id);
        }
    }

    /// Advances to the next slide or playlist entry on a slideshow or media source runtime.
    pub fn media_next(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_next();
            self.upload_runtime_frame_now(id);
        }
    }

    /// Steps backward to the previous slide or playlist entry on a slideshow or media source runtime.
    pub fn media_previous(&mut self, id: SourceId) {
        if let Some(rt) = self.source_runtimes.get_mut(&id) {
            rt.media_previous();
            self.upload_runtime_frame_now(id);
        }
    }

    /// Returns a live [`MediaTransportStatus`] snapshot for source `id`.
    #[must_use]
    pub fn media_status(&self, id: SourceId) -> MediaTransportStatus {
        if let Some(rt) = self.source_runtimes.get(&id) {
            MediaTransportStatus {
                is_playing: rt.media_is_playing(),
                cursor_ms: rt.media_cursor_ms().unwrap_or(0),
                duration_ms: rt.media_duration_ms().unwrap_or(0),
                slide_status: rt.media_slide_status(),
            }
        } else {
            MediaTransportStatus::default()
        }
    }

    /// Uploads the latest frame from `source_runtimes[id]` to the GPU compositor immediately, if available.
    fn upload_runtime_frame_now(&mut self, id: SourceId) {
        if let (Some(rt), Some(compositor)) = (self.source_runtimes.get(&id), &mut self.compositor)
        {
            if let Some(frame) = rt.video_frame() {
                if frame.is_valid() {
                    let _ = compositor.upload_source_rgba(
                        id,
                        frame.width,
                        frame.height,
                        frame.generation,
                        &frame.data,
                    );
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Multi-Profile & Multi-Scene-Collection Management
    // -------------------------------------------------------------------------

    /// Applies the active OS process priority and disables Windows 11 EcoQoS background
    /// throttling so unfocused video compositing and recording never drop to 30 FPS.
    pub fn apply_process_priority(&self) {
        let priority = self.engine.read().global.process_priority;
        apply_os_process_priority(priority);
    }

    /// Returns the resolved directory where recorded videos and screenshots are saved.
    #[must_use]
    pub fn recordings_dir(&self) -> PathBuf {
        resolve_recording_dir(&self.engine.read().profile, &self.config_dir)
    }

    /// Returns the directory containing persisted profile TOML files.
    #[must_use]
    pub fn active_profile_dir(&self) -> PathBuf {
        self.config_dir.join("profiles")
    }

    /// Lists all available profile names in `<config_dir>/profiles` plus the active in-memory profile.
    #[must_use]
    pub fn list_profiles(&self) -> Vec<String> {
        let profiles_dir = self.active_profile_dir();
        let mut names = Vec::new();

        if let Ok(entries) = fs::read_dir(&profiles_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
                {
                    let name = load_toml::<ProfileConfig>(&path)
                        .ok()
                        .map(|p| p.name)
                        .filter(|n| !n.trim().is_empty())
                        .or_else(|| {
                            path.file_stem()
                                .and_then(|s| s.to_str())
                                .map(str::to_owned)
                        });
                    if let Some(n) = name {
                        if !names.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&n)) {
                            names.push(n);
                        }
                    }
                }
            }
        }

        let current = self.engine.read().profile.name.clone();
        if !current.trim().is_empty()
            && !names
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&current))
        {
            names.push(current);
        }

        names.sort_by_key(|a| a.to_ascii_lowercase());
        names
    }

    /// Saves current configuration and switches to the persisted profile named `name`.
    ///
    /// # Errors
    ///
    /// Returns an error string if `name` is empty, does not exist, or fails to load.
    pub fn switch_profile(&mut self, name: &str) -> Result<(), String> {
        let target = name.trim();
        if target.is_empty() {
            return Err("Profile name cannot be empty".to_owned());
        }

        let _ = self.save_all();
        self.load_profile_by_name(target)
    }

    /// Creates a new profile named `name` (optionally duplicating the active profile),
    /// persists it to disk, and activates it immediately.
    ///
    /// # Errors
    ///
    /// Returns an error string if `name` is blank, already exists, or cannot be saved.
    pub fn create_profile(&mut self, name: &str, duplicate_current: bool) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Profile name cannot be empty".to_owned());
        }
        if self
            .list_profiles()
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            return Err(format!("Profile '{trimmed}' already exists"));
        }

        let _ = self.save_all();

        let (audio_info, replay_cfg) = {
            let mut eng = self.engine.write();
            let mut new_profile = if duplicate_current {
                eng.profile.clone()
            } else {
                ProfileConfig::default()
            };
            new_profile.name = trimmed.to_owned();

            let profile_path = self
                .active_profile_dir()
                .join(format!("{}.toml", sanitize_filename(trimmed)));
            save_toml_atomic(&profile_path, &new_profile)
                .map_err(|e| format!("Failed to save profile '{trimmed}': {e}"))?;

            eng.telemetry.target_fps = new_profile.video.fps();
            let audio_info = new_profile.audio;
            let replay_cfg = ReplayBufferConfig {
                max_time_secs: new_profile.simple_output.replay_buffer_secs,
                max_size_mb: new_profile.simple_output.replay_buffer_max_mb,
            };
            eng.profile = new_profile;
            eng.global.active_profile = trimmed.to_owned();
            eng.events.publish(EngineEvent::ProfileChanged {
                name: trimmed.to_owned(),
            });
            (audio_info, replay_cfg)
        };

        self.apply_profile_runtime_changes(audio_info, replay_cfg);
        self.save_global_only()?;
        Ok(())
    }

    /// Renames the currently active profile to `new_name` and updates its file on disk.
    ///
    /// # Errors
    ///
    /// Returns an error string if `new_name` is blank, conflicts with another profile,
    /// or saving fails.
    pub fn rename_current_profile(&mut self, new_name: &str) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("Profile name cannot be empty".to_owned());
        }

        let old_name = self.engine.read().profile.name.clone();
        if old_name == trimmed {
            return Ok(());
        }
        if self
            .list_profiles()
            .iter()
            .any(|n| !n.eq_ignore_ascii_case(&old_name) && n.eq_ignore_ascii_case(trimmed))
        {
            return Err(format!("Profile '{trimmed}' already exists"));
        }

        let profiles_dir = self.active_profile_dir();
        let old_path = profiles_dir.join(format!("{}.toml", sanitize_filename(&old_name)));
        let new_path = profiles_dir.join(format!("{}.toml", sanitize_filename(trimmed)));

        {
            let mut eng = self.engine.write();
            eng.profile.name = trimmed.to_owned();
            eng.global.active_profile = trimmed.to_owned();
            eng.save_profile(&new_path)
                .map_err(|e| format!("Failed to save renamed profile: {e}"))?;
            eng.events.publish(EngineEvent::ProfileChanged {
                name: trimmed.to_owned(),
            });
        }

        if old_path != new_path {
            let _ = fs::remove_file(&old_path);
            let _ = fs::remove_file(format!("{}.bak", old_path.display()));
        }

        self.save_global_only()?;
        Ok(())
    }

    /// Deletes the currently active profile from disk and switches to another available profile.
    ///
    /// # Errors
    ///
    /// Returns an error string if this is the last remaining profile or switching fails.
    pub fn remove_current_profile(&mut self) -> Result<(), String> {
        let current = self.engine.read().profile.name.clone();
        let profiles = self.list_profiles();
        if profiles.len() <= 1 {
            return Err("Cannot remove the last remaining profile".to_owned());
        }

        let next_name = profiles
            .iter()
            .find(|n| !n.eq_ignore_ascii_case(&current))
            .cloned()
            .ok_or_else(|| "No fallback profile available".to_owned())?;

        let old_path = self.find_profile_path(&current).unwrap_or_else(|| {
            self.active_profile_dir()
                .join(format!("{}.toml", sanitize_filename(&current)))
        });
        let _ = fs::remove_file(&old_path);
        let _ = fs::remove_file(format!("{}.bak", old_path.display()));

        self.load_profile_by_name(&next_name)
    }

    /// Lists all available scene collection names in `<config_dir>/scenes` plus the active collection.
    #[must_use]
    pub fn list_scene_collections(&self) -> Vec<String> {
        let scenes_dir = self.config_dir.join("scenes");
        let mut names = Vec::new();

        if let Ok(entries) = fs::read_dir(&scenes_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                {
                    let name = load_json::<SceneCollection>(&path)
                        .ok()
                        .map(|c| c.name)
                        .filter(|n| !n.trim().is_empty())
                        .or_else(|| {
                            path.file_stem()
                                .and_then(|s| s.to_str())
                                .map(str::to_owned)
                        });
                    if let Some(n) = name {
                        if !names.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&n)) {
                            names.push(n);
                        }
                    }
                }
            }
        }

        let current = self.engine.read().collection.name.clone();
        if !current.trim().is_empty()
            && !names
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&current))
        {
            names.push(current);
        }

        names.sort_by_key(|a| a.to_ascii_lowercase());
        names
    }

    /// Saves current configuration and switches to the persisted scene collection named `name`.
    ///
    /// # Errors
    ///
    /// Returns an error string if `name` is blank, not found, or fails to deserialize.
    pub fn switch_scene_collection(&mut self, name: &str) -> Result<(), String> {
        let target = name.trim();
        if target.is_empty() {
            return Err("Scene collection name cannot be empty".to_owned());
        }

        let _ = self.save_all();
        self.load_collection_by_name(target)
    }

    /// Creates a new scene collection named `name` (optionally duplicating the active collection),
    /// saves it to disk, activates it, and rebuilds all source runtimes.
    ///
    /// # Errors
    ///
    /// Returns an error string if `name` is blank, already exists, or cannot be saved.
    pub fn create_scene_collection(
        &mut self,
        name: &str,
        duplicate_current: bool,
    ) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Scene collection name cannot be empty".to_owned());
        }
        if self
            .list_scene_collections()
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            return Err(format!("Scene collection '{trimmed}' already exists"));
        }

        let _ = self.save_all();

        let scene_path = self
            .config_dir
            .join("scenes")
            .join(format!("{}.json", sanitize_filename(trimmed)));

        {
            let mut eng = self.engine.write();
            let mut new_col = if duplicate_current {
                eng.collection.clone()
            } else {
                let mut fresh = StudioEngine::new_default().collection;
                fresh.resolution = (
                    eng.profile.video.base_width.max(1),
                    eng.profile.video.base_height.max(1),
                );
                fresh
            };
            new_col.name = trimmed.to_owned();
            eng.collection = new_col;
            eng.global.active_collection = trimmed.to_owned();
            eng.active_transition = None;
            eng.undo_stack.clear();
            eng.save_collection(&scene_path)
                .map_err(|e| format!("Failed to save scene collection '{trimmed}': {e}"))?;
            eng.events.publish(EngineEvent::SceneCollectionChanged {
                name: trimmed.to_owned(),
            });
        }

        self.save_global_only()?;
        self.rebuild_all_runtimes();
        Ok(())
    }

    /// Renames the currently active scene collection to `new_name` and updates its JSON file.
    ///
    /// # Errors
    ///
    /// Returns an error string if `new_name` is blank, conflicts with another collection,
    /// or saving fails.
    pub fn rename_current_collection(&mut self, new_name: &str) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("Scene collection name cannot be empty".to_owned());
        }

        let old_name = self.engine.read().collection.name.clone();
        if old_name == trimmed {
            return Ok(());
        }
        if self
            .list_scene_collections()
            .iter()
            .any(|n| !n.eq_ignore_ascii_case(&old_name) && n.eq_ignore_ascii_case(trimmed))
        {
            return Err(format!("Scene collection '{trimmed}' already exists"));
        }

        let scenes_dir = self.config_dir.join("scenes");
        let old_path = scenes_dir.join(format!("{}.json", sanitize_filename(&old_name)));
        let new_path = scenes_dir.join(format!("{}.json", sanitize_filename(trimmed)));

        {
            let mut eng = self.engine.write();
            eng.collection.name = trimmed.to_owned();
            eng.global.active_collection = trimmed.to_owned();
            eng.save_collection(&new_path)
                .map_err(|e| format!("Failed to save renamed collection: {e}"))?;
            eng.events.publish(EngineEvent::SceneCollectionChanged {
                name: trimmed.to_owned(),
            });
        }

        if old_path != new_path {
            let _ = fs::remove_file(&old_path);
            let _ = fs::remove_file(format!("{}.bak", old_path.display()));
        }

        self.save_global_only()?;
        Ok(())
    }

    /// Deletes the currently active scene collection from disk and switches to another collection.
    ///
    /// # Errors
    ///
    /// Returns an error string if this is the last remaining collection or loading the fallback fails.
    pub fn remove_current_collection(&mut self) -> Result<(), String> {
        let current = self.engine.read().collection.name.clone();
        let collections = self.list_scene_collections();
        if collections.len() <= 1 {
            return Err("Cannot remove the last remaining scene collection".to_owned());
        }

        let next_name = collections
            .iter()
            .find(|n| !n.eq_ignore_ascii_case(&current))
            .cloned()
            .ok_or_else(|| "No fallback scene collection available".to_owned())?;

        let old_path = self.find_collection_path(&current).unwrap_or_else(|| {
            self.config_dir
                .join("scenes")
                .join(format!("{}.json", sanitize_filename(&current)))
        });
        let _ = fs::remove_file(&old_path);
        let _ = fs::remove_file(format!("{}.bak", old_path.display()));

        self.load_collection_by_name(&next_name)
    }

    // -------------------------------------------------------------------------
    // Missing Files, Screenshots, Remuxing, Color Tags & Tool Ticking
    // -------------------------------------------------------------------------

    /// Scans all sources, filters, and stinger transitions in the active scene collection
    /// for referenced local files that no longer exist on disk.
    ///
    /// Each entry is returned as `(owner_name, source_or_filter_type, missing_file_path)`.
    #[must_use]
    pub fn find_missing_files(&self) -> Vec<(String, String, String)> {
        let eng = self.engine.read();
        let mut missing = Vec::new();

        for src in &eng.collection.sources {
            let s = &src.settings;
            match src.type_id.as_str() {
                "image_source" => {
                    check_missing_path(&src.name, &src.type_id, s.get_str("file"), &mut missing);
                }
                "media_source" | "ffmpeg_source" => {
                    let is_local = if s.contains_key("is_local_file") {
                        s.get_bool("is_local_file")
                    } else {
                        true
                    };
                    if is_local {
                        check_missing_path(
                            &src.name,
                            &src.type_id,
                            s.get_str("local_file"),
                            &mut missing,
                        );
                    }
                }
                "text_source" | "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3"
                | "text_ft2_source" | "text_ft2_source_v2" | "text_pango_source" => {
                    if s.get_bool("read_from_file") {
                        check_missing_path(&src.name, &src.type_id, s.get_str("file"), &mut missing);
                    }
                }
                "slideshow" | "slideshow_v2" => {
                    if let Some(serde_json::Value::Array(items)) = s.get_value("files") {
                        for item in items {
                            let path_str = item
                                .as_str()
                                .or_else(|| item.get("value").and_then(serde_json::Value::as_str))
                                .unwrap_or("");
                            check_missing_path(&src.name, &src.type_id, path_str, &mut missing);
                        }
                    }
                }
                "browser_source" => {
                    if s.get_bool("is_local_file") {
                        check_missing_path(
                            &src.name,
                            &src.type_id,
                            s.get_str("local_file"),
                            &mut missing,
                        );
                    }
                }
                _ => {}
            }

            // Check image-backed video filters (LUT / Image Mask/Blend).
            for flt in &src.filters {
                let path_str = resolve_setting_str(&flt.settings, "image_path", "path");
                if !path_str.is_empty() {
                    let owner = format!("{} ({})", src.name, flt.name);
                    check_missing_path(&owner, &flt.type_id, path_str, &mut missing);
                }
            }
        }

        // Check stinger transition media paths.
        for tr in &eng.collection.transitions {
            if tr.type_id == "obs_stinger_transition" {
                check_missing_path(&tr.name, &tr.type_id, tr.settings.get_str("path"), &mut missing);
            }
        }

        missing
    }

    /// Captures the current Preview canvas as a PNG image saved inside [`Self::recordings_dir`].
    ///
    /// Reads back the GPU `preview_target` when the compositor is initialized, or renders a
    /// clean fallback buffer from active sources in headless mode.
    ///
    /// # Errors
    ///
    /// Returns an error string if the output directory cannot be created or PNG encoding fails.
    pub fn save_preview_screenshot(&mut self) -> Result<PathBuf, String> {
        let out_dir = self.recordings_dir();
        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed to create screenshot directory {}: {e}", out_dir.display()))?;

        let (width, height, rgba) = if let Some(compositor) = &self.compositor {
            match compositor.readback_preview_rgba() {
                Ok(buf) => buf,
                Err(err) => {
                    warn!(error = %err, "GPU preview readback failed; falling back to CPU frame");
                    self.fallback_preview_rgba()
                }
            }
        } else {
            self.fallback_preview_rgba()
        };

        let path = unique_output_path(
            &out_dir,
            &format!("Screenshot_{}", unix_timestamp_secs()),
            "png",
        );
        save_rgba_png(&path, width, height, rgba)?;
        info!(path = %path.display(), width, height, "saved preview screenshot");
        Ok(path)
    }

    /// Captures a PNG screenshot of a single source `id` into [`Self::recordings_dir`].
    ///
    /// # Errors
    ///
    /// Returns an error string if `id` does not exist, has no available video frame, or
    /// saving the PNG file fails.
    pub fn save_source_screenshot(&mut self, id: SourceId) -> Result<PathBuf, String> {
        let (source_name, type_id, settings) = self
            .engine
            .read()
            .get_source(id)
            .map(|r| (r.name.clone(), r.type_id.clone(), r.settings.clone()))
            .ok_or_else(|| "Source not found".to_owned())?;

        let (width, height, rgba) = if let Some(frame) = self
            .source_runtimes
            .get(&id)
            .and_then(|rt| rt.video_frame())
            .filter(|f| f.is_valid())
        {
            (frame.width, frame.height, frame.data.clone())
        } else if let Some(captured) = self
            .video_captures
            .get(&id)
            .and_then(AsyncVideoCapture::try_take_frame)
        {
            let rgba = if captured.is_bgra {
                let mut out = Vec::with_capacity(captured.data.len());
                for px in captured.data.chunks_exact(4) {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                    out.push(255);
                }
                out
            } else {
                captured.data
            };
            (captured.width, captured.height, rgba)
        } else if matches!(type_id.as_str(), "color_source" | "color_source_v3") {
            let w = (settings.get_i64("width").max(1) as u32).min(8192);
            let h = (settings.get_i64("height").max(1) as u32).min(8192);
            let packed = if settings.contains_key("color") {
                settings.get_color("color")
            } else {
                0xFFFF_FFFF
            };
            let px = [
                (packed & 0xFF) as u8,
                ((packed >> 8) & 0xFF) as u8,
                ((packed >> 16) & 0xFF) as u8,
                ((packed >> 24) & 0xFF) as u8,
            ];
            let mut data = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for _ in 0..(w as usize * h as usize) {
                data.extend_from_slice(&px);
            }
            (w, h, data)
        } else {
            return Err(format!(
                "Source '{source_name}' has no available video frame to screenshot"
            ));
        };

        let out_dir = self.recordings_dir();
        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed to create screenshot directory {}: {e}", out_dir.display()))?;

        let safe_name = sanitize_filename(&source_name);
        let path = unique_output_path(
            &out_dir,
            &format!("Screenshot_{safe_name}_{}", unix_timestamp_secs()),
            "png",
        );
        save_rgba_png(&path, width, height, rgba)?;
        info!(path = %path.display(), source = %source_name, width, height, "saved source screenshot");
        Ok(path)
    }

    /// Remuxes a recording file (`input`) into a standard non-fragmented MP4 file (`output`).
    ///
    /// Performs clean-room pure-Rust FLV-to-Hybrid-MP4 remuxing via [`HybridMp4Muxer`],
    /// validates and copies existing ISO BMFF MP4/MOV recordings, or delegates unsupported
    /// containers (such as MKV/TS) to `ffmpeg -c copy` when available on `PATH`.
    ///
    /// # Errors
    ///
    /// Returns an error string if `input` does not exist, paths collide, container parsing
    /// fails, or writing `output` fails.
    pub fn remux_recording_to_mp4(&self, input: &Path, output: &Path) -> Result<String, String> {
        if !input.is_file() {
            return Err(format!("Input file does not exist: {}", input.display()));
        }
        if input == output {
            return Err("Input and output paths must be different".to_owned());
        }
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("Failed to create output directory {}: {e}", parent.display())
                })?;
            }
        }

        let header = fs::read(input)
            .map_err(|e| format!("Failed to read input file {}: {e}", input.display()))?;
        if header.len() < 12 {
            return Err("Input recording is too small to be a valid media container".to_owned());
        }

        // 1. Clean-room pure-Rust FLV -> Hybrid MP4 remuxer.
        if &header[0..3] == b"FLV" {
            let (base_w, base_h, fps_num, fps_den, sample_rate, channels) = {
                let eng = self.engine.read();
                (
                    eng.profile.video.output_width.max(1),
                    eng.profile.video.output_height.max(1),
                    eng.profile.video.fps_num.max(1),
                    eng.profile.video.fps_den.max(1),
                    eng.profile.audio.sample_rate.max(1),
                    eng.profile.audio.speakers.channels() as u16,
                )
            };
            return remux_flv_bytes_to_mp4(
                &header,
                output,
                base_w,
                base_h,
                fps_num,
                fps_den,
                sample_rate,
                channels,
            );
        }

        // 2. Existing ISO BMFF / Hybrid MP4 / MOV container: validate ftyp box and write cleanly.
        if &header[4..8] == b"ftyp" {
            fs::write(output, &header)
                .map_err(|e| format!("Failed to write remuxed MP4 {}: {e}", output.display()))?;
            return Ok(format!(
                "Remuxed MP4 recording to {} ({} bytes)",
                output.display(),
                header.len()
            ));
        }

        // 3. Other containers (e.g. MKV/TS): attempt zero-reencode `ffmpeg -c copy` if installed.
        let status = std::process::Command::new("ffmpeg")
            .arg("-y")
            .arg("-i")
            .arg(input)
            .arg("-c")
            .arg("copy")
            .arg("-movflags")
            .arg("+faststart")
            .arg(output)
            .output();

        match status {
            Ok(out) if out.status.success() => {
                let bytes = fs::metadata(output).map_or(0, |m| m.len());
                Ok(format!(
                    "Remuxed {} to {} ({bytes} bytes)",
                    input.display(),
                    output.display()
                ))
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(format!(
                    "ffmpeg remux failed (status {}): {}",
                    out.status,
                    stderr.trim()
                ))
            }
            Err(_) => Err(format!(
                "Unsupported container '{}' for built-in remux (pure-Rust remux supports FLV/MP4/MOV; install ffmpeg for MKV/TS)",
                input.display()
            )),
        }
    }

    /// Sets or clears the optional RGBA color tag displayed for `item_id` inside `scene_id`.
    pub fn set_source_color_tag(
        &mut self,
        scene_id: SceneId,
        item_id: SceneItemId,
        color: Option<[u8; 4]>,
    ) {
        let mut eng = self.engine.write();
        let changed = eng
            .get_scene(scene_id)
            .and_then(|s| s.get_item(item_id))
            .is_some_and(|item| item.color_tag != color);
        if !changed {
            return;
        }
        eng.push_undo("Set Source Color Tag");
        if let Some(scene) = eng.get_scene_mut(scene_id) {
            if let Some(item) = scene.get_item_mut(item_id) {
                item.color_tag = color;
            }
        }
    }

    /// Advances live Studio tool state (Output Timer countdowns and Automatic Scene Switcher
    /// window-title polling) by `dt_sec` seconds.
    pub fn tick_tools(&mut self, dt_sec: f32, ui_state: &mut UiState) {
        let dt = if dt_sec.is_finite() && dt_sec > 0.0 {
            dt_sec.min(1.0)
        } else {
            0.0
        };
        if dt <= 0.0 {
            return;
        }

        // 1. Output Timer countdowns (Streaming & Recording).
        let (streaming, recording, recording_paused) = {
            let eng = self.engine.read();
            (eng.streaming, eng.recording, eng.recording_paused)
        };

        if streaming {
            if ui_state.output_timer.stream_remaining_secs.is_none()
                && ui_state.output_timer.auto_start_stream
                && ui_state.output_timer.stream_enabled
                && ui_state.output_timer.stream_secs > 0
            {
                ui_state.output_timer.stream_remaining_secs =
                    Some(f64::from(ui_state.output_timer.stream_secs));
            }
            if let Some(rem) = &mut ui_state.output_timer.stream_remaining_secs {
                *rem -= f64::from(dt);
                if *rem <= 0.0 {
                    ui_state.output_timer.stream_remaining_secs = None;
                    self.stop_streaming();
                    ui_state.set_status("Output Timer: Streaming stopped automatically");
                }
            }
        } else {
            ui_state.output_timer.stream_remaining_secs = None;
        }

        if recording {
            if ui_state.output_timer.record_remaining_secs.is_none()
                && ui_state.output_timer.auto_start_record
                && ui_state.output_timer.record_enabled
                && ui_state.output_timer.record_secs > 0
            {
                ui_state.output_timer.record_remaining_secs =
                    Some(f64::from(ui_state.output_timer.record_secs));
            }
            if let Some(rem) = &mut ui_state.output_timer.record_remaining_secs {
                if !(recording_paused && ui_state.output_timer.pause_with_record) {
                    *rem -= f64::from(dt);
                }
                if *rem <= 0.0 {
                    ui_state.output_timer.record_remaining_secs = None;
                    let _ = self.stop_recording();
                    ui_state.set_status("Output Timer: Recording stopped automatically");
                }
            }
        } else {
            ui_state.output_timer.record_remaining_secs = None;
        }

        // 2. Automatic Scene Switcher active foreground window polling.
        if ui_state.scene_switcher.active {
            let interval_sec =
                (ui_state.scene_switcher.check_interval_ms.max(50) as f32) / 1000.0;
            ui_state.scene_switcher.poll_accum_secs += dt;
            if ui_state.scene_switcher.poll_accum_secs >= interval_sec {
                ui_state.scene_switcher.poll_accum_secs = 0.0;
                if let Some(title) = active_foreground_window_title() {
                    self.apply_scene_switcher_title(&title, &mut ui_state.scene_switcher);
                }
            }
        }
    }

    /// Evaluates Automatic Scene Switcher rules against an observed window `title`
    /// and switches the Program scene if a matching scene differs from the active scene.
    fn apply_scene_switcher_title(&mut self, title: &str, switcher: &mut AutoSceneSwitcherState) {
        switcher.last_matched_title = title.to_owned();
        let lower_title = title.to_ascii_lowercase();

        let matched_scene = switcher
            .rules
            .iter()
            .find(|(pattern, _)| {
                !pattern.trim().is_empty()
                    && lower_title.contains(&pattern.trim().to_ascii_lowercase())
            })
            .map(|(_, scene)| scene.as_str())
            .or(switcher.default_scene.as_deref());

        let Some(target_scene_name) = matched_scene else {
            return;
        };

        let mut eng = self.engine.write();
        if let Some(target_id) = eng
            .collection
            .scenes
            .iter()
            .find(|s| s.name == target_scene_name)
            .map(|s| s.id)
        {
            if eng.collection.current_scene != Some(target_id) {
                let _ = eng.set_program_scene(target_id);
            }
        }
    }

    /// Performs clean shutdown: stops the embedded WebSocket server, finalizes any active
    /// recording, stops streaming, releases capture sessions, and saves configuration atomically.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.ws_handle.take() {
            self.tokio_rt.block_on(handle.shutdown());
            self.websocket_running = false;
            self.websocket_addr = None;
        }
        if let Some(handle) = self.mcp_handle.take() {
            self.tokio_rt.block_on(handle.shutdown());
            self.mcp_running = false;
            self.mcp_addr = None;
            self.mcp_token = None;
        }
        if self.recording_session.is_some() || self.mf_recorder.is_some() {
            let _ = self.stop_recording();
        }
        self.wait_for_finalizing_recordings();
        let is_streaming = self.engine.read().streaming;
        if is_streaming {
            self.stop_streaming();
        }
        self.video_captures.clear();
        self.video_capture_attempted.clear();
        self.audio_captures.clear();
        self.source_showing.clear();
        self.sysinfo_monitor.stop();
        self.mf_replay = None;
        self.mf_replay_timer.stop();
        self.replay_buffer.clear();
        self.replay_buffer_bytes = 0;

        if let Err(err) = self.save_all() {
            warn!(error = %err, "failed to save configuration on shutdown");
        }
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Rebuilds all built-in [`SourceRuntime`]s, capture sessions, and [`AudioMixer`]
    /// channels to mirror the current [`StudioEngine::collection`].
    ///
    /// Video capture sessions (`"display_capture"`, `"window_capture"`, `"game_capture"`,
    /// and `"camera_capture"`) are only opened for sources visible in the currently active
    /// scene(s); inactive scene captures are deferred until those scenes become active in
    /// [`Self::tick_and_render`].
    fn rebuild_all_runtimes(&mut self) {
        self.source_runtimes.clear();
        self.video_captures.clear();
        self.video_capture_gen.clear();
        self.video_capture_attempted.clear();
        self.audio_captures.clear();
        self.source_showing.clear();

        // Populate Settings -> Audio -> Global Audio Devices from the active scene collection.
        self.sync_global_audio_devices_from_collection();

        let (audio_info, sources, active_video_sources) = {
            let eng = self.engine.read();
            (
                eng.profile.audio,
                eng.collection.sources.clone(),
                collect_active_video_sources(&eng),
            )
        };

        self.audio_mixer = AudioMixer::new(audio_info);

        for mut rec in sources {
            if let Some(canonical) = canonical_builtin_type_id(&rec.type_id) {
                if let Some(rt) = SourceRegistry::create_with_settings(canonical, &rec.settings) {
                    if let Some(frame) = rt.video_frame() {
                        if frame.is_valid() {
                            if let Some(src_mut) = self.engine.write().get_source_mut(rec.id) {
                                src_mut.width = frame.width;
                                src_mut.height = frame.height;
                            }
                            if let Some(compositor) = &mut self.compositor {
                                let _ = compositor.upload_source_rgba(
                                    rec.id,
                                    frame.width,
                                    frame.height,
                                    frame.generation,
                                    &frame.data,
                                );
                            }
                        }
                    }
                    self.source_runtimes.insert(rec.id, rt);
                }
            } else if is_audio_capture_type(rec.type_id.as_str()) {
                self.open_capture_for_source(rec.id);
            } else if is_video_capture_type(rec.type_id.as_str())
                && active_video_sources.contains(&rec.id)
            {
                self.open_capture_for_source(rec.id);
                if rec.type_id == "game_capture" && rec.settings.get_bool("capture_audio") {
                    rec.caps.insert(SourceCaps::AUDIO);
                }
            } else if rec.type_id == "game_capture" && rec.settings.get_bool("capture_audio") {
                // Ensure companion per-process audio capture and `SourceCaps::AUDIO` are
                // active even for previously migrated JSONs or inactive scenes without
                // eagerly opening the video capture worker.
                if let Some(src_mut) = self.engine.write().get_source_mut(rec.id) {
                    src_mut.caps.insert(SourceCaps::AUDIO);
                }
                rec.caps.insert(SourceCaps::AUDIO);
                let raw_window = resolve_setting_str(&rec.settings, "window", "target_id");
                let audio_target = if !raw_window.is_empty() {
                    CaptureTargetId::new(raw_window)
                } else {
                    CaptureTargetId::new("any_fullscreen")
                };
                let priority = resolve_window_priority(&rec.settings);
                match self.open_process_audio_capture(audio_target, priority, false) {
                    Ok(session) => {
                        self.audio_captures.insert(rec.id, session);
                    }
                    Err(err) => {
                        warn!(id = ?rec.id, error = %err, "failed to open game capture companion audio");
                    }
                }
            } else if rec.type_id == "browser_source" {
                let w = rec.settings.get_i64("width");
                let h = rec.settings.get_i64("height");
                let reroute_audio = rec.settings.get_bool("reroute_audio");
                if let Some(src_mut) = self.engine.write().get_source_mut(rec.id) {
                    if src_mut.width == 0 {
                        src_mut.width = if w > 0 { w as u32 } else { 800 };
                    }
                    if src_mut.height == 0 {
                        src_mut.height = if h > 0 { h as u32 } else { 600 };
                    }
                    if reroute_audio {
                        src_mut.caps.insert(SourceCaps::AUDIO);
                    } else {
                        src_mut.caps.remove(SourceCaps::AUDIO);
                    }
                }
                if reroute_audio {
                    rec.caps.insert(SourceCaps::AUDIO);
                } else {
                    rec.caps.remove(SourceCaps::AUDIO);
                }
            }

            if rec.has_audio() {
                self.sync_source_audio(rec.id);
                self.sync_source_filters(rec.id);
            }
        }
    }

    /// Opens a per-process WASAPI/platform loopback audio capture session targeting `target_id`.
    fn open_process_audio_capture(
        &self,
        target_id: CaptureTargetId,
        priority: WindowMatchPriority,
        use_device_timing: bool,
    ) -> CaptureResult<Box<dyn AudioCaptureSession>> {
        self.capture_backend.open_audio(AudioCaptureConfig {
            target: AudioCaptureTarget::ProcessWindow {
                target_id,
                priority,
            },
            use_device_timing,
        })
    }

    /// Opens or re-opens a platform video or audio capture session for `id` based on its
    /// [`robs_core::SourceRecord::type_id`] and [`robs_core::SourceRecord::settings`].
    ///
    /// Resolves OBS Studio 32 native setting keys first (`monitor_id`, `window`, `cursor`,
    /// `capture_mode`, `capture_audio`, `video_device_id`) and falls back to legacy ROBS
    /// keys (`target_id`, `capture_cursor`).
    fn open_capture_for_source(&mut self, id: SourceId) {
        let Some((type_id, settings)) = self
            .engine
            .read()
            .get_source(id)
            .map(|r| (r.type_id.clone(), r.settings.clone()))
        else {
            return;
        };

        self.video_captures.remove(&id);
        self.audio_captures.remove(&id);

        match type_id.as_str() {
            "display_capture"
            | "monitor_capture"
            | "xshm_input"
            | "screen_capture"
            | "pipewire-desktop-capture-source" => {
                self.video_capture_attempted.insert(id);
                let raw_id = resolve_setting_str(&settings, "monitor_id", "target_id");
                let target_id = if !raw_id.is_empty() {
                    CaptureTargetId::new(raw_id)
                } else if let Some(first) = self.list_capture_targets(CaptureKind::Display).first()
                {
                    first.id.clone()
                } else {
                    return;
                };
                let cfg = DisplayCaptureConfig {
                    target_id,
                    capture_cursor: resolve_cursor_bool(&settings, true),
                    force_sdr: settings.get_bool("force_sdr"),
                };
                match self.capture_backend.open_display(cfg) {
                    Ok(session) => {
                        self.video_captures.insert(
                            id,
                            AsyncVideoCapture::new(
                                session,
                                Arc::clone(&self.capture_target_period_ns),
                            ),
                        );
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open display capture session");
                    }
                }
            }
            "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
                self.video_capture_attempted.insert(id);
                let raw_id = resolve_setting_str(&settings, "window", "target_id");
                let target_id = if !raw_id.is_empty() {
                    CaptureTargetId::new(raw_id)
                } else if let Some(first) = self.list_capture_targets(CaptureKind::Window).first() {
                    first.id.clone()
                } else {
                    return;
                };
                let priority = resolve_window_priority(&settings);
                let client_area = if settings.contains_key("client_area") {
                    settings.get_bool("client_area")
                } else {
                    true
                };
                let cfg = WindowCaptureConfig {
                    target_id,
                    priority,
                    capture_cursor: resolve_cursor_bool(&settings, true),
                    client_area,
                };
                match self.capture_backend.open_window(cfg) {
                    Ok(session) => {
                        self.video_captures.insert(
                            id,
                            AsyncVideoCapture::new(
                                session,
                                Arc::clone(&self.capture_target_period_ns),
                            ),
                        );
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open window capture session");
                    }
                }
            }
            "game_capture" => {
                self.video_capture_attempted.insert(id);
                let capture_mode = settings.get_str("capture_mode");
                let raw_window = resolve_setting_str(&settings, "window", "target_id");
                let target_id = if capture_mode.eq_ignore_ascii_case("window")
                    || (capture_mode.eq_ignore_ascii_case("hotkey") && !raw_window.is_empty())
                {
                    if !raw_window.is_empty() {
                        CaptureTargetId::new(raw_window)
                    } else if let Some(first) =
                        self.list_capture_targets(CaptureKind::Window).first()
                    {
                        first.id.clone()
                    } else {
                        CaptureTargetId::new("any_fullscreen")
                    }
                } else {
                    CaptureTargetId::new("any_fullscreen")
                };

                let priority = resolve_window_priority(&settings);
                let cfg = WindowCaptureConfig {
                    target_id: target_id.clone(),
                    priority,
                    capture_cursor: resolve_cursor_bool(&settings, true),
                    client_area: true,
                };
                match self.capture_backend.open_window(cfg) {
                    Ok(session) => {
                        self.video_captures.insert(
                            id,
                            AsyncVideoCapture::new(
                                session,
                                Arc::clone(&self.capture_target_period_ns),
                            ),
                        );
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open game capture session");
                    }
                }

                // Companion per-process audio capture when OBS "Capture Audio (BETA)" is enabled.
                let capture_audio = settings.get_bool("capture_audio");
                {
                    let mut eng = self.engine.write();
                    if let Some(rec) = eng.get_source_mut(id) {
                        if capture_audio {
                            rec.caps.insert(SourceCaps::AUDIO);
                        } else {
                            rec.caps.remove(SourceCaps::AUDIO);
                        }
                    }
                }
                if capture_audio {
                    let audio_target = if !raw_window.is_empty() {
                        CaptureTargetId::new(raw_window)
                    } else {
                        target_id
                    };
                    match self.open_process_audio_capture(audio_target, priority, false) {
                        Ok(session) => {
                            self.audio_captures.insert(id, session);
                        }
                        Err(err) => {
                            warn!(?id, error = %err, "failed to open game capture companion audio");
                        }
                    }
                    self.sync_source_audio(id);
                    self.sync_source_filters(id);
                } else {
                    self.audio_mixer.remove_source(id);
                }
            }
            "camera_capture"
            | "dshow_input"
            | "v4l2_input"
            | "av_capture_input"
            | "av_capture_input_v2"
            | "video_capture" => {
                self.video_capture_attempted.insert(id);
                let raw_id = resolve_setting_str(&settings, "video_device_id", "target_id");
                let target_id = if !raw_id.is_empty() {
                    CaptureTargetId::new(raw_id)
                } else if let Some(first) = self.list_capture_targets(CaptureKind::Camera).first() {
                    first.id.clone()
                } else {
                    return;
                };
                let (width, height) = parse_resolution(settings.get_str("resolution"));
                let fps = fps_from_frame_interval(settings.get_i64("frame_interval"));
                let cfg = CameraCaptureConfig {
                    target_id,
                    width,
                    height,
                    fps,
                };
                match self.capture_backend.open_camera(cfg) {
                    Ok(session) => {
                        self.video_captures.insert(
                            id,
                            AsyncVideoCapture::new(
                                session,
                                Arc::clone(&self.capture_target_period_ns),
                            ),
                        );
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open camera capture session");
                    }
                }
            }
            "process_audio_capture" | "wasapi_process_output_capture" => {
                let raw_id = resolve_setting_str(&settings, "window", "target_id");
                let target_id = if !raw_id.is_empty() {
                    CaptureTargetId::new(raw_id)
                } else if let Some(first) = self
                    .list_capture_targets(CaptureKind::ProcessAudio)
                    .into_iter()
                    .next()
                    .or_else(|| {
                        self.list_capture_targets(CaptureKind::Window)
                            .into_iter()
                            .next()
                    })
                {
                    first.id
                } else {
                    return;
                };
                let priority = resolve_window_priority(&settings);
                match self.open_process_audio_capture(
                    target_id,
                    priority,
                    settings.get_bool("use_device_timing"),
                ) {
                    Ok(session) => {
                        self.audio_captures.insert(id, session);
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open process audio capture session");
                    }
                }
            }
            "audio_input_capture"
            | "wasapi_input_capture"
            | "pulse_input_capture"
            | "coreaudio_input_capture"
            | "alsa_input_capture" => {
                let dev_id = settings.get_str("device_id");
                let target = if dev_id.is_empty() || dev_id.eq_ignore_ascii_case("default") {
                    AudioCaptureTarget::DefaultInput
                } else {
                    AudioCaptureTarget::Device(CaptureTargetId::new(dev_id))
                };
                let cfg = AudioCaptureConfig {
                    target,
                    use_device_timing: settings.get_bool("use_device_timing"),
                };
                match self.capture_backend.open_audio(cfg) {
                    Ok(session) => {
                        self.audio_captures.insert(id, session);
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open audio input capture session");
                    }
                }
            }
            "audio_output_capture"
            | "wasapi_output_capture"
            | "pulse_output_capture"
            | "coreaudio_output_capture" => {
                let dev_id = settings.get_str("device_id");
                let target = if dev_id.is_empty() || dev_id.eq_ignore_ascii_case("default") {
                    AudioCaptureTarget::DefaultOutput
                } else {
                    AudioCaptureTarget::Device(CaptureTargetId::new(dev_id))
                };
                let cfg = AudioCaptureConfig {
                    target,
                    use_device_timing: settings.get_bool("use_device_timing"),
                };
                match self.capture_backend.open_audio(cfg) {
                    Ok(session) => {
                        self.audio_captures.insert(id, session);
                    }
                    Err(err) => {
                        warn!(?id, error = %err, "failed to open audio output capture session");
                    }
                }
            }
            _ => {}
        }
    }

    /// Saves only `global.toml` atomically inside [`Self::config_dir`].
    fn save_global_only(&self) -> Result<(), String> {
        fs::create_dir_all(&self.config_dir)
            .map_err(|e| format!("Failed to create config dir: {e}"))?;
        let global_path = self.config_dir.join("global.toml");
        let eng = self.engine.read();
        save_toml_atomic(&global_path, &eng.global)
            .map_err(|e| format!("Failed to save global.toml: {e}"))
    }

    /// Locates the `.toml` file on disk for a profile named `name`.
    fn find_profile_path(&self, name: &str) -> Option<PathBuf> {
        let profiles_dir = self.active_profile_dir();
        let direct = profiles_dir.join(format!("{}.toml", sanitize_filename(name)));
        if direct.is_file() {
            return Some(direct);
        }
        let entries = fs::read_dir(&profiles_dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
            {
                if let Ok(prof) = load_toml::<ProfileConfig>(&path) {
                    if prof.name.eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    /// Loads profile `name` from disk into the engine and applies its audio/replay settings.
    fn load_profile_by_name(&mut self, name: &str) -> Result<(), String> {
        let path = self
            .find_profile_path(name)
            .ok_or_else(|| format!("Profile '{name}' not found"))?;

        let (audio_info, replay_cfg) = {
            let mut eng = self.engine.write();
            eng.load_profile(&path)
                .map_err(|e| format!("Failed to load profile '{name}': {e}"))?;
            (
                eng.profile.audio,
                ReplayBufferConfig {
                    max_time_secs: eng.profile.simple_output.replay_buffer_secs,
                    max_size_mb: eng.profile.simple_output.replay_buffer_max_mb,
                },
            )
        };

        self.apply_profile_runtime_changes(audio_info, replay_cfg);
        self.save_global_only()?;
        Ok(())
    }

    /// Updates live audio mixer, replay buffer limits, and encoder caches after a profile change.
    fn apply_profile_runtime_changes(
        &mut self,
        audio_info: robs_core::AudioInfo,
        replay_cfg: ReplayBufferConfig,
    ) {
        self.replay_buffer.set_config(replay_cfg);
        if self.recording_session.is_none() {
            self.video_encoder = None;
            self.audio_encoder = None;
        }
        if *self.audio_mixer.info() != audio_info {
            self.audio_mixer = AudioMixer::new(audio_info);
            let audio_ids: Vec<SourceId> = self
                .engine
                .read()
                .collection
                .sources
                .iter()
                .filter(|s| s.has_audio())
                .map(|s| s.id)
                .collect();
            for id in audio_ids {
                self.sync_source_audio(id);
                self.sync_source_filters(id);
            }
        }
    }

    /// Locates the `.json` file on disk for a scene collection named `name`.
    fn find_collection_path(&self, name: &str) -> Option<PathBuf> {
        let scenes_dir = self.config_dir.join("scenes");
        let direct = scenes_dir.join(format!("{}.json", sanitize_filename(name)));
        if direct.is_file() {
            return Some(direct);
        }
        let entries = fs::read_dir(&scenes_dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                if let Ok(col) = load_json::<SceneCollection>(&path) {
                    if col.name.eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    /// Loads scene collection `name` from disk into the engine and rebuilds all source runtimes.
    fn load_collection_by_name(&mut self, name: &str) -> Result<(), String> {
        let path = self
            .find_collection_path(name)
            .ok_or_else(|| format!("Scene collection '{name}' not found"))?;

        {
            let mut eng = self.engine.write();
            eng.load_collection(&path)
                .map_err(|e| format!("Failed to load scene collection '{name}': {e}"))?;
        }

        self.save_global_only()?;
        self.rebuild_all_runtimes();
        Ok(())
    }

    /// Synthesizes a CPU RGBA8 preview frame for headless screenshot fallback when no GPU is active.
    fn fallback_preview_rgba(&self) -> (u32, u32, Vec<u8>) {
        let active_ids = collect_active_video_sources(&self.engine.read());
        for id in active_ids {
            if let Some(frame) = self
                .source_runtimes
                .get(&id)
                .and_then(|rt| rt.video_frame())
                .filter(|f| f.is_valid())
            {
                return (frame.width, frame.height, frame.data.clone());
            }
        }
        let w = self.preview_size.0.clamp(1, 3840);
        let h = self.preview_size.1.clamp(1, 2160);
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        (w, h, rgba)
    }

    /// Resizes offscreen compositor targets and updates `egui` texture bindings if
    /// `profile.video` canvas or output dimensions changed.
    pub fn sync_compositor_dimensions(
        &mut self,
        render_state: Option<&eframe::egui_wgpu::RenderState>,
    ) {
        let (base_w, base_h, out_w, out_h) = {
            let eng = self.engine.read();
            let v = &eng.profile.video;
            (
                v.base_width.max(1),
                v.base_height.max(1),
                v.output_width.max(1),
                v.output_height.max(1),
            )
        };

        let Some(compositor) = &mut self.compositor else {
            self.preview_size = (base_w, base_h);
            self.program_size = (base_w, base_h);
            return;
        };

        let cur_out = (
            compositor.output_target().width(),
            compositor.output_target().height(),
        );
        if self.preview_size == (base_w, base_h) && cur_out == (out_w, out_h) {
            return;
        }

        if let Err(err) = compositor.resize_canvas(base_w, base_h, out_w, out_h) {
            warn!(error = %err, "failed to resize GPU compositor targets");
            return;
        }

        self.preview_size = (base_w, base_h);
        self.program_size = (base_w, base_h);

        if let Some(rs) = render_state {
            let mut renderer = rs.renderer.write();
            if let Some(prev_id) = self.preview_tex_id {
                renderer.update_egui_texture_from_wgpu_texture(
                    &rs.device,
                    compositor.preview_target().unorm_view(),
                    wgpu::FilterMode::Linear,
                    prev_id,
                );
            }
            if let Some(prog_id) = self.program_tex_id {
                renderer.update_egui_texture_from_wgpu_texture(
                    &rs.device,
                    compositor.program_target().unorm_view(),
                    wgpu::FilterMode::Linear,
                    prog_id,
                );
            }
        }
    }

    /// Lazily initializes or re-initializes the active video and audio encoders to match
    /// the current profile's [`robs_core::VideoInfo`] and [`robs_core::AudioInfo`].
    fn ensure_encoders(&mut self) {
        let (video_info, audio_info, video_bitrate, audio_bitrate, encoder_name) = {
            let eng = self.engine.read();
            (
                eng.profile.video.clone(),
                eng.profile.audio,
                eng.profile.simple_output.video_bitrate_kbps.max(500),
                eng.profile.simple_output.audio_bitrate_kbps.max(64),
                eng.profile.simple_output.video_encoder.clone(),
            )
        };

        let want_mjpeg = encoder_name.eq_ignore_ascii_case("mjpeg");
        let need_new_video = match &self.video_encoder {
            None => true,
            Some(enc) => {
                let c = enc.config();
                c.width != video_info.output_width.max(1)
                    || c.height != video_info.output_height.max(1)
                    || c.fps_num != video_info.fps_num.max(1)
                    || c.fps_den != video_info.fps_den.max(1)
                    || (want_mjpeg != matches!(enc, ActiveVideoEncoder::Mjpeg(_)))
            }
        };

        if need_new_video {
            let safe_video = robs_core::VideoInfo {
                output_width: video_info.output_width.max(1),
                output_height: video_info.output_height.max(1),
                fps_num: video_info.fps_num.max(1),
                fps_den: video_info.fps_den.max(1),
                ..video_info
            };
            let codec = if want_mjpeg {
                VideoCodec::Mjpeg
            } else {
                VideoCodec::H264
            };
            let vcfg = VideoEncoderConfig::from_video_info(&safe_video, codec, video_bitrate);
            self.video_encoder = if want_mjpeg {
                MjpegVideoEncoder::new(vcfg, 82)
                    .ok()
                    .map(ActiveVideoEncoder::Mjpeg)
            } else {
                match FfmpegH264Encoder::new(vcfg.clone()) {
                    Ok(enc) => {
                        info!(
                            width = vcfg.width,
                            height = vcfg.height,
                            bitrate_kbps = vcfg.bitrate_kbps,
                            "initialized ffmpeg libx264 video encoder"
                        );
                        Some(ActiveVideoEncoder::FfmpegH264(enc))
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "ffmpeg libx264 unavailable; falling back to synthetic H.264 encoder"
                        );
                        SyntheticH264Encoder::new(vcfg)
                            .ok()
                            .map(ActiveVideoEncoder::SyntheticH264)
                    }
                }
            };
            self.video_frame_pts = 0;
        }

        let need_new_audio = match &self.audio_encoder {
            None => true,
            Some(enc) => {
                let c = enc.config();
                c.sample_rate != audio_info.sample_rate.max(1) || c.speakers != audio_info.speakers
            }
        };

        if need_new_audio {
            let acfg = AudioEncoderConfig::from_audio_info(
                &audio_info,
                AudioCodec::PcmS16,
                audio_bitrate,
            );
            self.audio_encoder = PcmS16AudioEncoder::new(acfg).ok();
            self.audio_sample_pts = 0;
        }
    }

    /// Encodes one video frame and routes emitted packets to the active recording session
    /// and/or replay buffer.
    fn encode_and_dispatch_video_frame(&mut self, to_recording: bool, to_replay: bool) {
        let Some(video_enc) = &self.video_encoder else {
            return;
        };
        let cfg = video_enc.config().clone();
        let expected_bytes = (cfg.width as usize)
            .saturating_mul(cfg.height as usize)
            .saturating_mul(4);

        let readback_buf = self
            .compositor
            .as_ref()
            .and_then(|c| c.readback_output_rgba().ok())
            .filter(|(w, h, bytes)| {
                *w == cfg.width && *h == cfg.height && bytes.len() == expected_bytes
            })
            .map(|(_, _, bytes)| bytes);

        let pts = self.video_frame_pts;
        self.video_frame_pts = self.video_frame_pts.saturating_add(1);
        let ts_usec =
            (i128::from(pts) * i128::from(cfg.fps_den) * 1_000_000 / i128::from(cfg.fps_num.max(1)))
                as i64;

        let encoded = if let Some(ref gpu_rgba) = readback_buf {
            self.video_encoder
                .as_mut()
                .and_then(|enc| enc.encode_rgba(gpu_rgba, pts, ts_usec).ok())
        } else {
            if self.compositor.is_some() && (pts == 0 || pts % 300 == 0) {
                warn!(
                    pts,
                    width = cfg.width,
                    height = cfg.height,
                    "GPU compositor readback unavailable; encoding fallback scratch frame"
                );
            }
            if self.encode_rgba_scratch.len() != expected_bytes {
                self.encode_rgba_scratch.resize(expected_bytes, 0);
            }
            // Stamp frame index into the first 8 bytes so synthetic H.264 checksums vary per frame.
            if self.encode_rgba_scratch.len() >= 8 {
                self.encode_rgba_scratch[..8].copy_from_slice(&pts.to_le_bytes());
            }
            let scratch = &self.encode_rgba_scratch;
            self.video_encoder
                .as_mut()
                .and_then(|enc| enc.encode_rgba(scratch, pts, ts_usec).ok())
        };

        if let Some(pkts) = encoded {
            {
                let mut eng = self.engine.write();
                eng.telemetry.encode_total_frames =
                    eng.telemetry.encode_total_frames.saturating_add(1);
            }
            self.dispatch_encoded_packets(pkts, to_recording, to_replay);
        }
    }

    /// Routes encoded audio/video packets into the active recording session and/or replay buffer.
    fn dispatch_encoded_packets(
        &mut self,
        pkts: Vec<robs_media::EncoderPacket>,
        to_recording: bool,
        to_replay: bool,
    ) {
        for pkt in pkts {
            if to_recording && to_replay {
                if let Some(session) = &mut self.recording_session {
                    let _ = session.push_packet(pkt.clone());
                }
                self.replay_buffer.push(pkt);
            } else if to_recording {
                if let Some(session) = &mut self.recording_session {
                    let _ = session.push_packet(pkt);
                }
            } else if to_replay {
                self.replay_buffer.push(pkt);
            }
        }
    }

    /// Builds a [`HybridMp4Config`] aligned with the current active video and audio encoders.
    fn build_mp4_config(
        &self,
        flavor: Mp4Flavor,
        split_max_bytes: Option<u64>,
        split_max_duration_secs: Option<u64>,
    ) -> HybridMp4Config {
        let (video_info, audio_info) = {
            let eng = self.engine.read();
            (eng.profile.video.clone(), eng.profile.audio)
        };

        let video_cfg = match &self.video_encoder {
            Some(enc) => {
                let c = enc.config();
                Mp4VideoTrackConfig {
                    width: c.width,
                    height: c.height,
                    fps_num: c.fps_num,
                    fps_den: c.fps_den,
                    codec: enc.codec(),
                    extra_data: enc.mp4_extra_data(),
                }
            }
            None => Mp4VideoTrackConfig {
                width: video_info.output_width.max(1),
                height: video_info.output_height.max(1),
                fps_num: video_info.fps_num.max(1),
                fps_den: video_info.fps_den.max(1),
                codec: VideoCodec::H264,
                extra_data: Vec::new(),
            },
        };

        let audio_cfg = Mp4AudioTrackConfig {
            sample_rate: audio_info.sample_rate.max(1),
            channels: audio_info.speakers.channels() as u16,
            codec: AudioCodec::PcmS16,
            extra_data: Vec::new(),
        };

        HybridMp4Config {
            flavor,
            video: Some(video_cfg),
            audio_tracks: vec![audio_cfg],
            creation_time_mac_secs: unix_timestamp_secs().saturating_add(MAC_TO_UNIX_EPOCH_SECS),
            split_max_bytes,
            split_max_duration_secs,
        }
    }
}

/// Descriptor for one of the 6 OBS Studio Global Audio Device slots.
struct ObsGlobalAudioSlot {
    channel_key: &'static str,
    default_name: &'static str,
    type_id: &'static str,
}

/// Canonical 6 OBS Studio Global Audio Device slots in exact profile order.
const OBS_GLOBAL_AUDIO_SLOTS: [ObsGlobalAudioSlot; 6] = [
    ObsGlobalAudioSlot {
        channel_key: "DesktopAudioDevice1",
        default_name: "Desktop Audio",
        type_id: "audio_output_capture",
    },
    ObsGlobalAudioSlot {
        channel_key: "DesktopAudioDevice2",
        default_name: "Desktop Audio 2",
        type_id: "audio_output_capture",
    },
    ObsGlobalAudioSlot {
        channel_key: "AuxAudioDevice1",
        default_name: "Mic/Aux",
        type_id: "audio_input_capture",
    },
    ObsGlobalAudioSlot {
        channel_key: "AuxAudioDevice2",
        default_name: "Mic/Aux 2",
        type_id: "audio_input_capture",
    },
    ObsGlobalAudioSlot {
        channel_key: "AuxAudioDevice3",
        default_name: "Mic/Aux 3",
        type_id: "audio_input_capture",
    },
    ObsGlobalAudioSlot {
        channel_key: "AuxAudioDevice4",
        default_name: "Mic/Aux 4",
        type_id: "audio_input_capture",
    },
];

/// Recursively collects every [`SourceId`] referenced across all scenes and nested groups.
fn collect_all_scene_referenced_sources(engine: &StudioEngine) -> HashSet<SourceId> {
    fn visit(items: &[SceneItem], out: &mut HashSet<SourceId>) {
        for item in items {
            out.insert(item.source_id);
            if let Some(children) = &item.group_children {
                visit(children, out);
            }
        }
    }

    let mut out = HashSet::new();
    for scene in &engine.collection.scenes {
        visit(&scene.items, &mut out);
    }
    out
}

/// Resolves the [`SourceId`] occupying each of the 6 OBS global audio channel slots.
///
/// Matches explicit `settings.obs_global_channel` tags first, then falls back to unreferenced
/// `audio_output_capture` / `audio_input_capture` sources in collection order for collections
/// migrated before channel tagging was added.
fn find_global_audio_slot_sources(
    engine: &StudioEngine,
    all_referenced: &HashSet<SourceId>,
) -> [Option<SourceId>; 6] {
    let mut slots: [Option<SourceId>; 6] = [None; 6];
    let mut used: HashSet<SourceId> = HashSet::new();

    // Pass 1: explicit `obs_global_channel` tags.
    for src in &engine.collection.sources {
        let tag = src.settings.get_str("obs_global_channel");
        if tag.is_empty() {
            continue;
        }
        if let Some(idx) = OBS_GLOBAL_AUDIO_SLOTS
            .iter()
            .position(|slot| slot.channel_key == tag)
        {
            if slots[idx].is_none() {
                slots[idx] = Some(src.id);
                used.insert(src.id);
            }
        }
    }

    // Pass 2: fallback to unreferenced global audio capture sources in collection order.
    for src in &engine.collection.sources {
        if used.contains(&src.id) || all_referenced.contains(&src.id) {
            continue;
        }
        if is_audio_output_capture_type(src.type_id.as_str()) {
            if let Some(slot) = slots[0..=1].iter_mut().find(|s| s.is_none()) {
                *slot = Some(src.id);
                used.insert(src.id);
            }
        } else if is_audio_input_capture_type(src.type_id.as_str()) {
            if let Some(slot) = slots[2..=5].iter_mut().find(|s| s.is_none()) {
                *slot = Some(src.id);
                used.insert(src.id);
            }
        }
    }

    slots
}

/// Returns `true` if `source` effectively produces OBS Studio 32.0.2 Audio Mixer output.
fn source_has_effective_audio(source: &SourceRecord) -> bool {
    match source.type_id.as_str() {
        "browser_source" => source.settings.get_bool("reroute_audio"),
        "game_capture" => source.settings.get_bool("capture_audio"),
        _ => source.has_audio(),
    }
}

/// Collects all [`SourceId`]s that should actively mix into [`AudioMixer`] on the current frame:
/// global audio channels plus visible items inside the active Program scene and active
/// [`robs_core::ActiveTransition`] scenes (recursing into visible groups and visible nested scenes).
fn collect_active_audio_sources(engine: &StudioEngine) -> HashSet<SourceId> {
    fn visit_visible(
        engine: &StudioEngine,
        items: &[SceneItem],
        visited_scenes: &mut HashSet<SceneId>,
        out: &mut HashSet<SourceId>,
    ) {
        for item in items {
            if !item.visible {
                continue;
            }
            out.insert(item.source_id);
            if let Some(children) = &item.group_children {
                visit_visible(engine, children, visited_scenes, out);
            }
            let target_scene_id = SceneId::from_uuid(item.source_id.as_uuid());
            let nested_scene = engine.get_scene(target_scene_id).or_else(|| {
                let is_scene_source = engine
                    .get_source(item.source_id)
                    .is_some_and(|rec| rec.kind == SourceKind::Scene || rec.type_id == "scene");
                if is_scene_source {
                    engine.collection.scenes.iter().find(|s| s.name == item.name)
                } else {
                    None
                }
            });
            if let Some(nested) = nested_scene {
                if visited_scenes.insert(nested.id) {
                    visit_visible(engine, &nested.items, visited_scenes, out);
                }
            }
        }
    }

    let all_referenced = collect_all_scene_referenced_sources(engine);
    let mut visible_in_program = HashSet::new();
    let mut visited_scenes = HashSet::new();
    let mut scene_ids = Vec::with_capacity(3);

    if let Some(program_id) = engine.collection.current_scene {
        scene_ids.push(program_id);
    }
    if let Some(tr) = &engine.active_transition {
        if !scene_ids.contains(&tr.from_scene) {
            scene_ids.push(tr.from_scene);
        }
        if !scene_ids.contains(&tr.to_scene) {
            scene_ids.push(tr.to_scene);
        }
    }

    for scene_id in scene_ids {
        if visited_scenes.insert(scene_id) {
            if let Some(scene) = engine.get_scene(scene_id) {
                visit_visible(engine, &scene.items, &mut visited_scenes, &mut visible_in_program);
            }
        }
    }

    let mut active_audio = HashSet::new();
    for source in &engine.collection.sources {
        if !source_has_effective_audio(source) {
            continue;
        }
        let is_global = !source.settings.get_str("obs_global_channel").is_empty()
            || !all_referenced.contains(&source.id);
        if is_global || visible_in_program.contains(&source.id) {
            active_audio.insert(source.id);
        }
    }

    active_audio
}

/// Collects all [`SourceId`]s referenced by visible items in the currently rendered scenes:
/// the Program scene, the Preview scene (when Studio Mode is enabled), both endpoints
/// of any in-flight [`robs_core::ActiveTransition`], and any nested scene sources.
fn collect_active_video_sources(engine: &StudioEngine) -> HashSet<SourceId> {
    fn visit_items(
        engine: &StudioEngine,
        items: &[SceneItem],
        visited_scenes: &mut HashSet<SceneId>,
        out: &mut HashSet<SourceId>,
    ) {
        for item in items {
            if !item.visible {
                continue;
            }
            out.insert(item.source_id);
            if let Some(children) = &item.group_children {
                visit_items(engine, children, visited_scenes, out);
            }
            // Follow nested scene sources recursively so their visible children stay active.
            let target_scene_id = SceneId::from_uuid(item.source_id.as_uuid());
            let is_scene_source = engine
                .get_source(item.source_id)
                .is_some_and(|rec| rec.kind == SourceKind::Scene || rec.type_id == "scene");
            if is_scene_source {
                if let Some(nested) = engine
                    .get_scene(target_scene_id)
                    .or_else(|| engine.collection.scenes.iter().find(|s| s.name == item.name))
                {
                    if visited_scenes.insert(nested.id) {
                        visit_items(engine, &nested.items, visited_scenes, out);
                    }
                }
            }
        }
    }

    let mut active = HashSet::new();
    let mut visited_scenes = HashSet::new();
    let mut scene_ids = Vec::with_capacity(4);

    if let Some(program_id) = engine.collection.current_scene {
        scene_ids.push(program_id);
    }
    if engine.global.ui.studio_mode {
        if let Some(preview_id) = engine.collection.current_preview_scene {
            if !scene_ids.contains(&preview_id) {
                scene_ids.push(preview_id);
            }
        }
    }
    if let Some(tr) = &engine.active_transition {
        if !scene_ids.contains(&tr.from_scene) {
            scene_ids.push(tr.from_scene);
        }
        if !scene_ids.contains(&tr.to_scene) {
            scene_ids.push(tr.to_scene);
        }
    }

    for scene_id in scene_ids {
        if visited_scenes.insert(scene_id) {
            if let Some(scene) = engine.get_scene(scene_id) {
                visit_items(engine, &scene.items, &mut visited_scenes, &mut active);
            }
        }
    }

    active
}

/// Maps a ROBS or legacy OBS source `type_id` to its canonical [`SourceRegistry`] type ID.
fn canonical_builtin_type_id(type_id: &str) -> Option<&'static str> {
    match type_id {
        "color_source" | "color_source_v3" => Some("color_source"),
        "image_source" => Some("image_source"),
        "slideshow" | "slideshow_v2" => Some("slideshow"),
        "text_source" | "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3"
        | "text_ft2_source" | "text_ft2_source_v2" | "text_pango_source" => Some("text_source"),
        "test_pattern" => Some("test_pattern"),
        "media_source" | "ffmpeg_source" => Some("media_source"),
        _ => None,
    }
}

/// Returns `true` if `type_id` is a platform video capture source (or OBS legacy alias).
fn is_video_capture_type(type_id: &str) -> bool {
    matches!(
        type_id,
        "display_capture"
            | "monitor_capture"
            | "xshm_input"
            | "screen_capture"
            | "pipewire-desktop-capture-source"
            | "window_capture"
            | "xcomposite_input"
            | "pipewire-window-capture-source"
            | "game_capture"
            | "camera_capture"
            | "dshow_input"
            | "v4l2_input"
            | "av_capture_input"
            | "av_capture_input_v2"
            | "video_capture"
    )
}

/// Returns `true` if `type_id` is an audio input capture source (or OBS legacy alias).
fn is_audio_input_capture_type(type_id: &str) -> bool {
    matches!(
        type_id,
        "audio_input_capture"
            | "wasapi_input_capture"
            | "pulse_input_capture"
            | "coreaudio_input_capture"
            | "alsa_input_capture"
    )
}

/// Returns `true` if `type_id` is an audio output capture source (or OBS legacy alias).
fn is_audio_output_capture_type(type_id: &str) -> bool {
    matches!(
        type_id,
        "audio_output_capture"
            | "wasapi_output_capture"
            | "pulse_output_capture"
            | "coreaudio_output_capture"
    )
}

/// Returns `true` if `type_id` is a platform audio capture source (or OBS legacy alias).
fn is_audio_capture_type(type_id: &str) -> bool {
    is_audio_input_capture_type(type_id)
        || is_audio_output_capture_type(type_id)
        || matches!(
            type_id,
            "process_audio_capture" | "wasapi_process_output_capture"
        )
}

/// Returns `true` if `type_id` is any platform video or audio capture source.
fn is_capture_type(type_id: &str) -> bool {
    is_video_capture_type(type_id) || is_audio_capture_type(type_id)
}

/// Resolves a string setting checking OBS native key `primary` first, then legacy `fallback`.
fn resolve_setting_str<'a>(settings: &'a Settings, primary: &str, fallback: &str) -> &'a str {
    let p = settings.get_str(primary);
    if !p.is_empty() {
        p
    } else {
        settings.get_str(fallback)
    }
}

/// Resolves cursor-capture visibility, prioritizing explicit user-edited values on `"cursor"`
/// or `"capture_cursor"` before falling back to schema defaults.
fn resolve_cursor_bool(settings: &Settings, default_val: bool) -> bool {
    if settings.has_user_value("cursor") {
        settings.get_bool("cursor")
    } else if settings.has_user_value("capture_cursor") {
        settings.get_bool("capture_cursor")
    } else if settings.contains_key("cursor") {
        settings.get_bool("cursor")
    } else if settings.contains_key("capture_cursor") {
        settings.get_bool("capture_cursor")
    } else {
        default_val
    }
}

/// Resolves OBS window match priority integer (`0 = Title`, `1 = Class`, `2 = Executable`).
fn resolve_window_priority(settings: &Settings) -> WindowMatchPriority {
    match settings.get_i64("priority") {
        0 => WindowMatchPriority::Title,
        2 => WindowMatchPriority::Executable,
        _ => WindowMatchPriority::Class,
    }
}

/// Parses a `"WxH"` resolution string into `(width, height)`, defaulting to `(1280, 720)`.
fn parse_resolution(raw: &str) -> (u32, u32) {
    let trimmed = raw.trim();
    if let Some((w_str, h_str)) = trimmed.split_once('x').or_else(|| trimmed.split_once('X')) {
        if let (Ok(w), Ok(h)) = (w_str.trim().parse::<u32>(), h_str.trim().parse::<u32>()) {
            if w > 0 && h > 0 {
                return (w.min(8192), h.min(8192));
            }
        }
    }
    (1280, 720)
}

/// Converts an OBS DirectShow 100-nanosecond frame interval into integer FPS (default `30`).
fn fps_from_frame_interval(interval: i64) -> u32 {
    if interval > 0 {
        ((10_000_000_i64 / interval).clamp(1, 240)) as u32
    } else {
        30
    }
}

/// Checks if `raw_path` refers to a missing local filesystem path and appends a report tuple.
fn check_missing_path(
    owner_name: &str,
    type_id: &str,
    raw_path: &str,
    out: &mut Vec<(String, String, String)>,
) {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("rtmp://")
        || lower.starts_with("rtmps://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("srt://")
        || lower.starts_with("udp://")
        || lower.starts_with("tcp://")
    {
        return;
    }
    if !Path::new(trimmed).exists() {
        out.push((owner_name.to_owned(), type_id.to_owned(), trimmed.to_owned()));
    }
}

/// Writes tightly packed RGBA8 pixels as a PNG file to `path`.
fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: Vec<u8>) -> Result<(), String> {
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| format!("Invalid RGBA buffer dimensions {width}x{height}"))?;
    img.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("Failed to encode PNG {}: {e}", path.display()))
}

/// Clean-room pure-Rust FLV container demuxer + [`HybridMp4Muxer`] soft-remuxer.
#[allow(clippy::too_many_arguments)]
fn remux_flv_bytes_to_mp4(
    bytes: &[u8],
    output: &Path,
    default_width: u32,
    default_height: u32,
    fps_num: u32,
    fps_den: u32,
    default_sample_rate: u32,
    default_channels: u16,
) -> Result<String, String> {
    if bytes.len() < 13 || &bytes[0..3] != b"FLV" {
        return Err("Invalid FLV file header".to_owned());
    }
    let data_offset = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]) as usize;
    let mut pos = data_offset.saturating_add(4); // Skip PreviousTagSize0
    if pos > bytes.len() {
        return Err("Truncated FLV header".to_owned());
    }

    let mut video_codec: Option<VideoCodec> = None;
    let mut video_extra: Vec<u8> = Vec::new();
    let mut audio_codec: Option<AudioCodec> = None;
    let mut audio_extra: Vec<u8> = Vec::new();
    let mut packets: Vec<EncoderPacket> = Vec::new();

    while pos + 11 <= bytes.len() {
        let tag_type = bytes[pos];
        let data_size = ((bytes[pos + 1] as usize) << 16)
            | ((bytes[pos + 2] as usize) << 8)
            | (bytes[pos + 3] as usize);
        let ts_low = ((bytes[pos + 4] as u32) << 16)
            | ((bytes[pos + 5] as u32) << 8)
            | (bytes[pos + 6] as u32);
        let ts_ext = (bytes[pos + 7] as u32) << 24;
        let timestamp_ms = ts_ext | ts_low;

        let payload_start = pos + 11;
        let payload_end = payload_start.saturating_add(data_size);
        if payload_end > bytes.len() {
            break;
        }
        let payload = &bytes[payload_start..payload_end];
        pos = payload_end.saturating_add(4); // Advance past trailing PreviousTagSize

        match tag_type {
            9 if !payload.is_empty() => {
                // FLV video tag
                let b0 = payload[0];
                let is_ex = (b0 & 0x80) != 0;
                if is_ex && payload.len() >= 5 {
                    let frame_type = (b0 >> 4) & 0x07;
                    let pkt_type = b0 & 0x0F;
                    let fourcc = &payload[1..5];
                    let codec = match fourcc {
                        b"hvc1" => VideoCodec::Hevc,
                        b"av01" => VideoCodec::Av1,
                        _ => VideoCodec::H264,
                    };
                    video_codec = Some(codec);
                    if pkt_type == 0 {
                        video_extra = payload[5..].to_vec();
                    } else if pkt_type == 1 && payload.len() >= 8 {
                        let cts_ms = read_si24(&payload[5..8]);
                        let dts_ms = i64::from(timestamp_ms);
                        let pts_ms = dts_ms.saturating_add(i64::from(cts_ms));
                        let keyframe = frame_type == 1;
                        packets.push(EncoderPacket {
                            data: Arc::from(&payload[8..]),
                            kind: PacketKind::Video,
                            track_idx: 0,
                            pts: pts_ms,
                            dts: dts_ms,
                            timebase_num: 1,
                            timebase_den: 1000,
                            dts_usec: dts_ms.saturating_mul(1000),
                            sys_dts_usec: dts_ms.saturating_mul(1000),
                            keyframe,
                            priority: if keyframe {
                                NalPriority::Highest
                            } else {
                                NalPriority::High
                            },
                            drop_priority: NalPriority::Disposable,
                        });
                    }
                } else if !is_ex && (b0 & 0x0F) == 7 && payload.len() >= 5 {
                    // Legacy AVC (H.264)
                    video_codec = Some(VideoCodec::H264);
                    let frame_type = (b0 >> 4) & 0x0F;
                    let avc_pkt_type = payload[1];
                    if avc_pkt_type == 0 {
                        video_extra = payload[5..].to_vec();
                    } else if avc_pkt_type == 1 {
                        let cts_ms = read_si24(&payload[2..5]);
                        let dts_ms = i64::from(timestamp_ms);
                        let pts_ms = dts_ms.saturating_add(i64::from(cts_ms));
                        let keyframe = frame_type == 1;
                        packets.push(EncoderPacket {
                            data: Arc::from(&payload[5..]),
                            kind: PacketKind::Video,
                            track_idx: 0,
                            pts: pts_ms,
                            dts: dts_ms,
                            timebase_num: 1,
                            timebase_den: 1000,
                            dts_usec: dts_ms.saturating_mul(1000),
                            sys_dts_usec: dts_ms.saturating_mul(1000),
                            keyframe,
                            priority: if keyframe {
                                NalPriority::Highest
                            } else {
                                NalPriority::High
                            },
                            drop_priority: NalPriority::Disposable,
                        });
                    }
                }
            }
            8 if !payload.is_empty() => {
                // FLV audio tag
                let b0 = payload[0];
                let sound_fmt = (b0 >> 4) & 0x0F;
                if sound_fmt == 10 && payload.len() >= 2 {
                    audio_codec = Some(AudioCodec::Aac);
                    if payload[1] == 0 {
                        audio_extra = payload[2..].to_vec();
                    } else if payload[1] == 1 {
                        let dts_ms = i64::from(timestamp_ms);
                        packets.push(EncoderPacket {
                            data: Arc::from(&payload[2..]),
                            kind: PacketKind::Audio,
                            track_idx: 0,
                            pts: dts_ms,
                            dts: dts_ms,
                            timebase_num: 1,
                            timebase_den: 1000,
                            dts_usec: dts_ms.saturating_mul(1000),
                            sys_dts_usec: dts_ms.saturating_mul(1000),
                            keyframe: true,
                            priority: NalPriority::Highest,
                            drop_priority: NalPriority::Highest,
                        });
                    }
                } else if (sound_fmt == 0 || sound_fmt == 3) && payload.len() > 1 {
                    audio_codec = Some(AudioCodec::PcmS16);
                    let dts_ms = i64::from(timestamp_ms);
                    packets.push(EncoderPacket {
                        data: Arc::from(&payload[1..]),
                        kind: PacketKind::Audio,
                        track_idx: 0,
                        pts: dts_ms,
                        dts: dts_ms,
                        timebase_num: 1,
                        timebase_den: 1000,
                        dts_usec: dts_ms.saturating_mul(1000),
                        sys_dts_usec: dts_ms.saturating_mul(1000),
                        keyframe: true,
                        priority: NalPriority::Highest,
                        drop_priority: NalPriority::Highest,
                    });
                }
            }
            _ => {}
        }
    }

    if packets.is_empty() {
        return Err("FLV file contains no remuxable audio or video packets".to_owned());
    }

    let video_cfg = video_codec.map(|codec| Mp4VideoTrackConfig {
        width: default_width.max(1),
        height: default_height.max(1),
        fps_num: fps_num.max(1),
        fps_den: fps_den.max(1),
        codec,
        extra_data: video_extra,
    });
    let audio_tracks = audio_codec
        .map(|codec| {
            vec![Mp4AudioTrackConfig {
                sample_rate: default_sample_rate.max(1),
                channels: default_channels.max(1),
                codec,
                extra_data: audio_extra,
            }]
        })
        .unwrap_or_default();

    let cfg = HybridMp4Config {
        flavor: Mp4Flavor::HybridMp4,
        video: video_cfg,
        audio_tracks,
        creation_time_mac_secs: unix_timestamp_secs().saturating_add(MAC_TO_UNIX_EPOCH_SECS),
        split_max_bytes: None,
        split_max_duration_secs: None,
    };

    let mut muxer = HybridMp4Muxer::create(output, cfg)
        .map_err(|e| format!("Failed to initialize MP4 remuxer: {e}"))?;
    for pkt in &packets {
        muxer
            .write_packet(pkt)
            .map_err(|e| format!("Failed to remux packet: {e}"))?;
    }
    let stats = muxer
        .finalize()
        .map_err(|e| format!("Failed to finalize remuxed MP4: {e}"))?;

    Ok(format!(
        "Remuxed FLV to {} ({} packets, {} bytes)",
        output.display(),
        stats.packets_written,
        stats.bytes_written
    ))
}

/// Decodes a signed 24-bit big-endian integer (used for FLV AVC/HEVC composition time offsets).
fn read_si24(b: &[u8]) -> i32 {
    let raw = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
    if (raw & 0x0080_0000) != 0 {
        (raw | 0xFF00_0000) as i32
    } else {
        raw as i32
    }
}

/// Queries the title of the currently active OS foreground window, if available.
fn active_foreground_window_title() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetForegroundWindow() -> *mut std::ffi::c_void;
            fn GetWindowTextW(
                hwnd: *mut std::ffi::c_void,
                lp_string: *mut u16,
                n_max_count: i32,
            ) -> i32;
        }
        // SAFETY: Standard Win32 user32 calls querying the foreground window title into a stack buffer.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Refreshes process CPU usage (%) and resident memory usage (MiB) via `sysinfo` using
/// minimal `ProcessRefreshKind` (CPU + memory only; skips global core counters, exe/env/disk I/O).
fn poll_system_metrics(sys: &mut System) -> (f32, f64) {
    let cpu_count = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get) as f32;

    if let Ok(pid) = get_current_pid() {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        if let Some(proc_info) = sys.process(pid) {
            let proc_cpu = (proc_info.cpu_usage() / cpu_count).clamp(0.0, 100.0);
            let mem_mb = proc_info.memory() as f64 / (1024.0 * 1024.0);
            return (proc_cpu, mem_mb);
        }
    }

    sys.refresh_memory();
    let cpu = sys.global_cpu_usage().clamp(0.0, 100.0);
    let mem_mb = sys.used_memory() as f64 / (1024.0 * 1024.0);
    (cpu, mem_mb)
}

/// Atomically writes `global.toml`, active profile TOML, and active scene collection JSON.
fn save_config_snapshots(
    config_dir: &Path,
    global_snap: &GlobalConfig,
    profile_snap: &ProfileConfig,
    collection_snap: &SceneCollection,
) -> Result<(), String> {
    static CONFIG_SAVE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = CONFIG_SAVE_LOCK.lock();

    fs::create_dir_all(config_dir)
        .map_err(|e| format!("Failed to create config dir: {e}"))?;

    let global_path = config_dir.join("global.toml");
    save_toml_atomic(&global_path, global_snap)
        .map_err(|e| format!("Failed to save global.toml: {e}"))?;

    let profile_file = format!("{}.toml", sanitize_filename(&profile_snap.name));
    let profile_path = config_dir.join("profiles").join(profile_file);
    if let Some(parent) = profile_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    save_toml_atomic(&profile_path, profile_snap)
        .map_err(|e| format!("Failed to save profile: {e}"))?;

    let scene_file = format!("{}.json", sanitize_filename(&collection_snap.name));
    let scene_path = config_dir.join("scenes").join(scene_file);
    if let Some(parent) = scene_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    robs_core::save_json_atomic(&scene_path, collection_snap)
        .map_err(|e| format!("Failed to save scene collection: {e}"))?;

    Ok(())
}

/// Builds a hardware [`MfRecorderConfig`] matching the active OBS-compatible [`ProfileConfig`].
fn build_mf_recorder_config_from_profile(
    profile: &ProfileConfig,
    output_path: PathBuf,
    fragmented: bool,
) -> MfRecorderConfig {
    let (v_kbps, a_kbps, rec_encoder_name, rec_rate_control, rec_cq_level, rec_preset, rec_tune, rec_keyint_sec) =
        match profile.output_mode {
            OutputMode::Simple => (
                profile.simple_output.video_bitrate_kbps.max(20_000),
                profile.simple_output.audio_bitrate_kbps.max(160),
                profile.simple_output.video_encoder.clone(),
                "CQP".to_owned(),
                18u32,
                profile.simple_output.encoder_preset.clone(),
                "hq".to_owned(),
                2u32,
            ),
            OutputMode::Advanced => {
                let adv = &profile.advanced_output;
                let enc_name = if adv.rec_video_encoder.trim().is_empty()
                    || adv.rec_video_encoder.eq_ignore_ascii_case("Use stream encoder")
                {
                    adv.video_encoder.clone()
                } else {
                    adv.rec_video_encoder.clone()
                };
                let base_kbps = adv
                    .rec_bitrate_kbps
                    .max(adv.ffmpeg_video_bitrate_kbps)
                    .max(20_000);
                (
                    base_kbps,
                    adv.track_bitrates[0].max(160),
                    enc_name,
                    adv.rec_rate_control.clone(),
                    adv.rec_cq_level,
                    adv.rec_preset.clone(),
                    adv.rec_tune.clone(),
                    adv.rec_keyint_sec,
                )
            }
        };

    let out_w = profile.video.output_width.max(16);
    let out_h = profile.video.output_height.max(16);
    let fps_num = profile.video.fps_num.max(1);
    let fps_den = profile.video.fps_den.max(1);
    let eff_fps = ((f64::from(fps_num) / f64::from(fps_den)).round() as u32).clamp(1, 480);
    let enc_lower = rec_encoder_name.to_ascii_lowercase();
    let prefer_hevc = enc_lower.contains("hevc") || enc_lower.contains("h265");
    let rc_upper = rec_rate_control.trim().to_ascii_uppercase();
    let quality_mode = matches!(
        rc_upper.as_str(),
        "CQP" | "CRF" | "ICQ" | "LA_ICQ" | "QVBR" | ""
    );
    let cq = rec_cq_level.clamp(1, 51);
    let quality_level = 108u32.saturating_sub(cq).clamp(60, 98);
    let mut quality_vs_speed = match rec_preset.trim().to_ascii_lowercase().as_str() {
        "p1" | "ultrafast" | "superfast" => 0,
        "p2" | "veryfast" => 15,
        "p3" | "faster" => 30,
        "p4" | "fast" => 40,
        "p5" | "medium" => 50,
        "p6" | "slow" => 75,
        "p7" | "slower" | "veryslow" => 95,
        _ => 40,
    };
    if eff_fps > 120 {
        quality_vs_speed = quality_vs_speed.min(15);
    }
    let tune_lower = rec_tune.trim().to_ascii_lowercase();
    let low_latency = eff_fps > 120
        || tune_lower == "ll"
        || tune_lower == "ull"
        || !tune_lower.contains("lookahead");
    let pixel_fps_scale =
        (f64::from(out_w) * f64::from(out_h) * f64::from(eff_fps)) / (1920.0 * 1080.0 * 60.0);
    let quality_floor_kbps = if quality_mode {
        (35_000.0 * pixel_fps_scale.max(0.5).powf(0.65)).round() as u32
    } else {
        0
    };
    let target_bitrate_bps = v_kbps
        .max(quality_floor_kbps)
        .saturating_mul(1000)
        .clamp(6_000_000, 150_000_000);

    MfRecorderConfig {
        output_path,
        width: out_w,
        height: out_h,
        fps_num: eff_fps,
        fps_den: 1,
        video_bitrate_bps: target_bitrate_bps,
        prefer_hevc,
        quality_mode,
        quality_level,
        explicit_qp: quality_mode.then_some(cq),
        quality_vs_speed,
        low_latency,
        keyint_sec: rec_keyint_sec,
        fragmented,
        audio_sample_rate: profile.audio.sample_rate.max(44_100),
        audio_channels: profile.audio.speakers.channels().min(2) as u16,
        audio_bitrate_bps: a_kbps.saturating_mul(1000),
    }
}

/// Loads `global.toml`, the active profile, and the active scene collection from `dir`
/// into `engine` (automatically falling back to `.bak` backups if a primary file was
/// interrupted during an unexpected power loss or reboot). Returns `true` if a persisted
/// scene collection was loaded.
fn load_persisted_engine_state(dir: &Path, engine: &mut StudioEngine) -> bool {
    let global_path = dir.join("global.toml");
    let global_bak = dir.join("global.toml.bak");
    if global_path.is_file() {
        match load_toml::<GlobalConfig>(&global_path) {
            Ok(global) => engine.global = global,
            Err(err) => {
                warn!(path = %global_path.display(), error = %err, "failed to load global.toml; trying backup");
                if global_bak.is_file() {
                    if let Ok(global) = load_toml::<GlobalConfig>(&global_bak) {
                        engine.global = global;
                    }
                }
            }
        }
    } else if global_bak.is_file() {
        if let Ok(global) = load_toml::<GlobalConfig>(&global_bak) {
            engine.global = global;
        }
    }

    let profiles_dir = dir.join("profiles");
    let preferred_profile = profiles_dir.join(format!(
        "{}.toml",
        sanitize_filename(&engine.global.active_profile)
    ));
    let profile_path = if preferred_profile.is_file() {
        Some(preferred_profile)
    } else {
        find_first_file_with_ext(&profiles_dir, "toml")
    };
    if let Some(path) = profile_path {
        if let Err(err) = engine.load_profile(&path) {
            warn!(path = %path.display(), error = %err, "failed to load profile; trying backup");
            let bak = path.with_extension("toml.bak");
            if bak.is_file() {
                let _ = engine.load_profile(&bak);
            }
        }
    }

    let scenes_dir = dir.join("scenes");
    let preferred_scene = scenes_dir.join(format!(
        "{}.json",
        sanitize_filename(&engine.global.active_collection)
    ));
    let scene_path = if preferred_scene.is_file() {
        Some(preferred_scene)
    } else {
        find_first_file_with_ext(&scenes_dir, "json")
    };

    if let Some(path) = scene_path {
        match engine.load_collection(&path) {
            Ok(()) => return true,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to load scene collection; trying backup");
                let bak = path.with_extension("json.bak");
                if bak.is_file() && engine.load_collection(&bak).is_ok() {
                    return true;
                }
            }
        }
    }

    false
}

/// Seeds a crisp starter scene containing an animated SMPTE color-bar test pattern
/// (with subtle stereo sine tone for live mixer meters) and a `"ROBS Studio"` text overlay.
fn seed_starter_scene(engine: &mut StudioEngine) {
    let Some(scene_id) = engine.collection.scenes.first().map(|s| s.id) else {
        return;
    };

    let canvas_w = engine.profile.video.base_width.max(1) as f32;
    let canvas_h = engine.profile.video.base_height.max(1) as f32;

    // 1. Live animated SMPTE Test Pattern with gentle 440 Hz reference tone.
    if let Ok(pattern_id) = engine.create_source(
        "test_pattern",
        "SMPTE Test Pattern",
        SourceKind::Input,
        SourceCaps::VIDEO | SourceCaps::AUDIO | SourceCaps::SRGB,
    ) {
        if let Some(rec) = engine.get_source_mut(pattern_id) {
            let mut s = SourceRegistry::default_settings_for("test_pattern").unwrap_or_default();
            s.set_i64("width", 1280);
            s.set_i64("height", 720);
            s.set_bool("animate", true);
            s.set_bool("tone_enabled", true);
            s.set_f64("tone_freq_hz", 440.0);
            s.set_f64("tone_volume", 0.08);
            rec.settings = s;
            rec.width = 1280;
            rec.height = 720;
        }
        if let Ok(item_id) = engine.add_source_to_scene(scene_id, pattern_id) {
            let transform = Transform2D {
                pos: Vec2::ZERO,
                bounds_type: BoundsType::ScaleInner,
                bounds: Vec2::new(canvas_w, canvas_h),
                scale_ref: Vec2::new(canvas_w, canvas_h),
                ..Transform2D::default()
            };
            let _ = engine.set_item_transform(scene_id, item_id, transform);
        }
    }

    // 2. Crisp "ROBS Studio" title banner overlay.
    if let Ok(text_id) = engine.create_source(
        "text_source",
        "ROBS Studio",
        SourceKind::Input,
        SourceCaps::VIDEO | SourceCaps::CUSTOM_DRAW | SourceCaps::SRGB,
    ) {
        if let Some(rec) = engine.get_source_mut(text_id) {
            let mut s = SourceRegistry::default_settings_for("text_source").unwrap_or_default();
            s.set_str("text", "ROBS Studio");
            s.set_font(
                "font",
                &FontDesc {
                    face: "Arial".to_owned(),
                    style: "Bold".to_owned(),
                    size: 72,
                    bold: true,
                    ..FontDesc::default()
                },
            );
            s.set_bool("outline", true);
            s.set_i64("outline_size", 4);
            s.set_bool("drop_shadow", true);
            rec.settings = s;
        }
        if let Ok(item_id) = engine.add_source_to_scene(scene_id, text_id) {
            let transform = Transform2D {
                pos: Vec2::new(64.0, 56.0),
                scale_ref: Vec2::new(canvas_w, canvas_h),
                ..Transform2D::default()
            };
            let _ = engine.set_item_transform(scene_id, item_id, transform);
        }
    }

    // Clear startup undo entries so Undo starts clean on fresh launch.
    engine.undo_stack.clear();
}

/// Converts persistent [`SourceAudioSettings`] into a live [`SourceMixerConfig`].
fn source_audio_to_mixer_config(audio: &SourceAudioSettings) -> SourceMixerConfig {
    SourceMixerConfig {
        volume: audio.volume,
        muted: audio.muted,
        balance: audio.balance,
        force_mono: audio.force_mono,
        sync_offset_ms: audio.sync_offset_ms,
        mixers_mask: audio.mixers_mask,
        monitoring: audio.monitoring,
        push_to_mute: audio.push_to_mute,
        ptm_active: false,
        push_to_talk: audio.push_to_talk,
        ptt_active: false,
    }
}

/// Constructs a boxed pure-Rust [`AudioFilter`] from a persisted [`FilterRecord`].
fn build_audio_filter_from_record(rec: &FilterRecord) -> Option<Box<dyn AudioFilter>> {
    let s = &rec.settings;
    let mut filter: Box<dyn AudioFilter> = match rec.type_id.as_str() {
        "gain_filter" => {
            let db = if s.contains_key("db") {
                s.get_f64("db") as f32
            } else {
                0.0
            };
            Box::new(GainFilter::new(GainConfig { db }))
        }
        "invert_polarity_filter" => Box::new(InvertPolarityFilter::new()),
        "compressor_filter" => {
            let mut cfg = CompressorConfig::default();
            if s.contains_key("ratio") {
                cfg.ratio = s.get_f64("ratio") as f32;
            }
            if s.contains_key("threshold") {
                cfg.threshold_db = s.get_f64("threshold") as f32;
            }
            if s.contains_key("attack_time") {
                cfg.attack_ms = s.get_f64("attack_time") as f32;
            }
            if s.contains_key("release_time") {
                cfg.release_ms = s.get_f64("release_time") as f32;
            }
            if s.contains_key("output_gain") {
                cfg.output_gain_db = s.get_f64("output_gain") as f32;
            }
            Box::new(CompressorFilter::new(cfg))
        }
        "limiter_filter" => {
            let mut cfg = LimiterConfig::default();
            if s.contains_key("threshold") {
                cfg.threshold_db = s.get_f64("threshold") as f32;
            }
            if s.contains_key("release_time") {
                cfg.release_ms = s.get_f64("release_time") as f32;
            }
            Box::new(LimiterFilter::new(cfg))
        }
        "noise_gate_filter" => {
            let mut cfg = NoiseGateConfig::default();
            if s.contains_key("close_threshold") {
                cfg.close_threshold_db = s.get_f64("close_threshold") as f32;
            }
            if s.contains_key("open_threshold") {
                cfg.open_threshold_db = s.get_f64("open_threshold") as f32;
            }
            if s.contains_key("attack_time") {
                cfg.attack_ms = s.get_f64("attack_time") as f32;
            }
            if s.contains_key("hold_time") {
                cfg.hold_ms = s.get_f64("hold_time") as f32;
            }
            if s.contains_key("release_time") {
                cfg.release_ms = s.get_f64("release_time") as f32;
            }
            Box::new(NoiseGateFilter::new(cfg))
        }
        "expander_filter" => {
            let mut cfg = ExpanderConfig::default();
            if s.contains_key("ratio") {
                cfg.ratio = s.get_f64("ratio") as f32;
            }
            if s.contains_key("threshold") {
                cfg.threshold_db = s.get_f64("threshold") as f32;
            }
            if s.contains_key("attack_time") {
                cfg.attack_ms = s.get_f64("attack_time") as f32;
            }
            if s.contains_key("release_time") {
                cfg.release_ms = s.get_f64("release_time") as f32;
            }
            if s.contains_key("output_gain") {
                cfg.output_gain_db = s.get_f64("output_gain") as f32;
            }
            if s.get_str("detector").eq_ignore_ascii_case("peak") {
                cfg.detector = DetectorMode::Peak;
            }
            Box::new(ExpanderFilter::new(cfg))
        }
        "upward_compressor_filter" => {
            let mut cfg = UpwardCompressorConfig::default();
            if s.contains_key("ratio") {
                cfg.ratio = s.get_f64("ratio") as f32;
            }
            if s.contains_key("threshold") {
                cfg.threshold_db = s.get_f64("threshold") as f32;
            }
            if s.contains_key("attack_time") {
                cfg.attack_ms = s.get_f64("attack_time") as f32;
            }
            if s.contains_key("release_time") {
                cfg.release_ms = s.get_f64("release_time") as f32;
            }
            if s.contains_key("output_gain") {
                cfg.output_gain_db = s.get_f64("output_gain") as f32;
            }
            if s.contains_key("knee_width") {
                cfg.knee_width_db = s.get_f64("knee_width") as f32;
            }
            Box::new(UpwardCompressorFilter::new(cfg))
        }
        "basic_eq_filter" | "eq_filter" | "three_band_eq_filter" => {
            let mut cfg = ThreeBandEqConfig::default();
            if s.contains_key("low") {
                cfg.low_db = s.get_f64("low") as f32;
            }
            if s.contains_key("mid") {
                cfg.mid_db = s.get_f64("mid") as f32;
            }
            if s.contains_key("high") {
                cfg.high_db = s.get_f64("high") as f32;
            }
            Box::new(ThreeBandEqFilter::new(cfg))
        }
        "noise_suppress_filter" | "noise_suppress_filter_v2" => {
            let mut cfg = SpectralNoiseSuppressConfig::default();
            if s.contains_key("suppress_level") {
                cfg.suppress_level_db = s.get_f64("suppress_level") as f32;
            }
            if s.contains_key("noise_floor_adapt_rate") {
                cfg.noise_floor_adapt_rate = s.get_f64("noise_floor_adapt_rate") as f32;
            }
            Box::new(SpectralNoiseSuppressFilter::new(cfg))
        }
        _ => return None,
    };

    filter.set_enabled(rec.enabled);
    Some(filter)
}

/// Disables Windows 11 EcoQoS / background timer throttling (`ProcessPowerThrottling`)
/// and applies the configured [`robs_core::ProcessPriority`] class so unfocused ROBS
/// compositing and recording keep full frame rate even while gaming in another window.
#[cfg(target_os = "windows")]
fn apply_os_process_priority(priority: robs_core::ProcessPriority) {
    use std::ffi::c_void;

    #[repr(C)]
    struct ProcessPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    const PROCESS_POWER_THROTTLING: i32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
    const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;

    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
    const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn SetPriorityClass(h_process: *mut c_void, dw_priority_class: u32) -> i32;
        fn SetProcessInformation(
            h_process: *mut c_void,
            process_information_class: i32,
            process_information: *const c_void,
            process_information_size: u32,
        ) -> i32;
    }

    // SAFETY: Standard Win32 process priority & power throttling APIs on current process handle.
    unsafe {
        let proc = GetCurrentProcess();
        // Opt out of Windows 11 Efficiency Mode / EcoQoS and unfocused timer coarsening.
        let mut throttling = ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            state_mask: 0,
        };
        let _ = SetProcessInformation(
            proc,
            PROCESS_POWER_THROTTLING,
            (&mut throttling as *mut ProcessPowerThrottlingState).cast::<c_void>(),
            std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
        );

        let class_flag = match priority {
            robs_core::ProcessPriority::High => HIGH_PRIORITY_CLASS,
            robs_core::ProcessPriority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            robs_core::ProcessPriority::Normal => NORMAL_PRIORITY_CLASS,
            robs_core::ProcessPriority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            robs_core::ProcessPriority::Idle => IDLE_PRIORITY_CLASS,
        };
        let _ = SetPriorityClass(proc, class_flag);
    }
}

/// Applies the configured process priority (no-op on non-Windows targets).
#[cfg(not(target_os = "windows"))]
fn apply_os_process_priority(_priority: robs_core::ProcessPriority) {}

/// Resolves the target recording output directory from `profile`, falling back to
/// `<config_dir>/recordings` when unset, and normalizing path separators for the host OS.
fn resolve_recording_dir(profile: &ProfileConfig, config_dir: &Path) -> PathBuf {
    let configured = match profile.output_mode {
        OutputMode::Simple => profile.simple_output.recording_path.trim(),
        OutputMode::Advanced => {
            let adv = &profile.advanced_output;
            if adv.rec_type == robs_core::AdvancedRecType::CustomFfmpeg
                && !adv.ffmpeg_url.trim().is_empty()
            {
                adv.ffmpeg_url.trim()
            } else if !adv.record_path.trim().is_empty() {
                adv.record_path.trim()
            } else {
                profile.simple_output.recording_path.trim()
            }
        }
    };
    if configured.is_empty() {
        return config_dir.join("recordings");
    }
    #[cfg(target_os = "windows")]
    {
        let is_unc = configured.starts_with(r"\\");
        let mut norm = String::with_capacity(configured.len());
        let mut prev_sep = false;
        for ch in configured.chars() {
            let is_sep = ch == '/' || ch == '\\';
            if is_sep {
                if !prev_sep {
                    norm.push('\\');
                }
                prev_sep = true;
            } else {
                norm.push(ch);
                prev_sep = false;
            }
        }
        if is_unc {
            norm.insert(0, '\\');
        }
        while norm.len() > 3 && norm.ends_with('\\') {
            norm.pop();
        }
        PathBuf::from(norm)
    }
    #[cfg(not(target_os = "windows"))]
    {
        PathBuf::from(configured)
    }
}

/// Produces a unique source name within `engine`, appending `" 2"`, `" 3"`, etc. on conflict.
fn make_unique_source_name(engine: &StudioEngine, base: &str) -> String {
    if !engine.collection.sources.iter().any(|s| s.name == base) {
        return base.to_owned();
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base} {suffix}");
        if !engine
            .collection
            .sources
            .iter()
            .any(|s| s.name == candidate)
        {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

/// Sanitizes an arbitrary profile or scene collection name into a safe filename stem.
fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Untitled".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns the first sorted file inside `dir` whose extension matches `ext`, if any.
fn find_first_file_with_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    let mut matches: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Generates a non-colliding file path `<dir>/<stem>.<ext>` (appending `-1`, `-2`, ... if taken).
fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    let mut counter = 1u32;
    loop {
        let candidate = dir.join(format!("{stem}-{counter}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

/// Returns the current wall-clock Unix timestamp in whole seconds.
fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_config_dir(label: &str) -> PathBuf {
        let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "robs_app_runtime_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp config dir");
        dir
    }

    #[test]
    fn headless_startup_seeds_starter_scene_and_ticks_live_audio_meters() {
        let dir = temp_config_dir("starter_tick");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        // Starter scene should have TestPatternSource + TextSource.
        let pattern_id = {
            let eng = rt.engine.read();
            assert_eq!(eng.collection.sources.len(), 2);
            eng.collection
                .sources
                .iter()
                .find(|s| s.type_id == "test_pattern")
                .expect("starter test_pattern source")
                .id
        };

        // Tick several frames at 60 FPS so audio quanta & volmeters populate.
        for _ in 0..10 {
            rt.tick_and_render(1.0 / 60.0, None);
        }

        let snap = rt.volmeter_for(pattern_id);
        assert!(
            !snap.channels.is_empty(),
            "test pattern with tone_enabled should drive live volmeter channels"
        );
        assert!(
            snap.channels[0].peak_db > -60.0,
            "expected audible peak on starter tone, got {} dB",
            snap.channels[0].peak_db
        );

        let eng = rt.engine.read();
        assert_eq!(eng.telemetry.render_total_frames, 10);
        assert!(eng.telemetry.active_fps > 0.0);

        drop(eng);
        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_and_add_sources_filters_and_persistence_roundtrip() {
        let dir = temp_config_dir("sources_and_filters");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        let color_id = rt
            .create_and_add_source("color_source", "Backdrop")
            .expect("create color_source");
        let dup_color_id = rt
            .create_and_add_source("color_source", "Backdrop")
            .expect("duplicate name should auto-deduplicate");
        assert_ne!(color_id, dup_color_id);

        let audio_in = rt
            .create_and_add_source("audio_input_capture", "Mic")
            .expect("create audio_input_capture");
        let _audio_out = rt
            .create_and_add_source("audio_output_capture", "Desktop")
            .expect("create audio_output_capture");
        let _disp = rt
            .create_and_add_source("display_capture", "Monitor")
            .expect("create display_capture");

        // Attach audio filters and verify sync_source_filters populates AudioMixer chain.
        {
            let mut eng = rt.engine.write();
            let mut gain = FilterRecord::new("gain_filter", "Boost", true);
            gain.settings.set_f64("db", 6.0);
            eng.add_filter(audio_in, gain).expect("add gain filter");

            let comp = FilterRecord::new("compressor_filter", "Comp", true);
            eng.add_filter(audio_in, comp).expect("add comp filter");
        }
        rt.sync_source_filters(audio_in);
        assert_eq!(
            rt.audio_mixer
                .source_filters_mut(audio_in)
                .expect("mixer filter chain")
                .len(),
            2
        );

        // Save all configs and verify reload restores sources without reseeding.
        rt.save_all().expect("save_all");
        let expected_count = rt.engine.read().collection.sources.len();

        let rt2 = StudioRuntime::new_with_config_dir(dir.clone());
        assert_eq!(rt2.engine.read().collection.sources.len(), expected_count);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_pause_stop_recording_and_replay_buffer_write_valid_mp4() {
        let dir = temp_config_dir("recording_replay");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        // Start Hybrid MP4 recording.
        let rec_path = rt.start_recording().expect("start_recording");
        assert!(rt.engine.read().recording);
        assert!(!rt.engine.read().recording_paused);

        for _ in 0..8 {
            rt.tick_and_render(1.0 / 30.0, None);
        }

        rt.toggle_pause_recording();
        assert!(rt.engine.read().recording_paused);
        rt.toggle_pause_recording();
        assert!(!rt.engine.read().recording_paused);

        for _ in 0..4 {
            rt.tick_and_render(1.0 / 30.0, None);
        }

        let summary = rt.stop_recording().expect("stop_recording");
        assert!(summary.contains("Saved recording"));
        assert!(!rt.engine.read().recording);
        assert!(rec_path.is_file());
        assert!(fs::metadata(&rec_path).expect("mp4 metadata").len() > 64);

        // Exercise Replay Buffer capture + save.
        rt.toggle_replay_buffer();
        assert!(rt.engine.read().replay_buffer_active);
        for _ in 0..8 {
            rt.tick_and_render(1.0 / 30.0, None);
        }
        assert!(rt.replay_buffer_bytes > 0);
        let replay_path = rt.save_replay_buffer().expect("save_replay_buffer");
        assert!(replay_path.is_file());
        assert!(fs::metadata(&replay_path).expect("replay metadata").len() > 64);
        rt.toggle_replay_buffer();
        assert_eq!(rt.replay_buffer_bytes, 0);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_validation_and_websocket_server_toggle() {
        let dir = temp_config_dir("stream_ws");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        // Blank server/key must be rejected.
        assert!(rt.start_streaming().is_err());

        {
            let mut eng = rt.engine.write();
            eng.profile.stream.service = "Twitch".to_owned();
            eng.profile.stream.stream_key = "live_test_key_123".to_owned();
            // Request an ephemeral port so parallel tests never collide on 4455.
            eng.profile.websocket.bind_address = "127.0.0.1".to_owned();
            eng.profile.websocket.port = 0;
            eng.profile.websocket.auth_enabled = false;
        }

        rt.start_streaming().expect("start_streaming with Twitch + key");
        assert!(rt.engine.read().streaming);
        rt.tick_and_render(1.0 / 60.0, None);
        assert_eq!(rt.streaming_elapsed_hms().len(), 8);
        rt.stop_streaming();
        assert!(!rt.engine.read().streaming);

        // Toggle embedded WebSocket v5 server on and off.
        // First verify that auth_enabled=true with empty password is rejected (no silent downgrade).
        {
            let mut eng = rt.engine.write();
            eng.profile.websocket.auth_enabled = true;
            eng.profile.websocket.password.clear();
        }
        assert!(
            rt.toggle_websocket_server().is_err(),
            "WebSocket server must refuse to start with auth_enabled=true and empty password"
        );
        assert!(!rt.websocket_running);

        // Verify MCP server is disabled by default (strictly opt-in).
        assert!(!rt.mcp_running);
        assert!(rt.mcp_token.is_none());

        {
            let mut eng = rt.engine.write();
            eng.profile.websocket.auth_enabled = false;
        }
        let started = rt
            .toggle_websocket_server()
            .expect("start websocket server");
        assert!(started);
        assert!(rt.websocket_running);
        assert!(rt.websocket_addr.is_some());

        let stopped = rt
            .toggle_websocket_server()
            .expect("stop websocket server");
        assert!(!stopped);
        assert!(!rt.websocket_running);
        assert!(rt.websocket_addr.is_none());

        rt.reset_stats();
        assert_eq!(rt.engine.read().telemetry.render_total_frames, 0);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_video_capture_converts_off_thread_overwrites_stale_and_drops_cleanly() {
        use std::sync::atomic::AtomicUsize;
        use robs_capture::{
            CapturePixelFormat, CaptureResult, CaptureStatus, CapturedVideoFrame,
        };
        use robs_core::{ColorRange, ColorSpace};

        struct MockCaptureSession {
            polls: Arc<AtomicUsize>,
            produce: Arc<AtomicBool>,
        }

        impl VideoCaptureSession for MockCaptureSession {
            fn status(&self) -> CaptureStatus {
                CaptureStatus::Active
            }

            fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
                Ok(())
            }

            fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
                if !self.produce.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                let n = self.polls.fetch_add(1, Ordering::Relaxed) as u8;
                // 2x1 BGRA8 pixels: (B=10, G=20, R=n, A=0), (B=1, G=2, R=3, A=42)
                Ok(Some(CapturedVideoFrame {
                    timestamp_ns: u64::from(n) * 16_000_000,
                    width: 2,
                    height: 1,
                    format: CapturePixelFormat::Bgra8,
                    color_space: ColorSpace::Srgb,
                    color_range: ColorRange::Full,
                    data: vec![10, 20, n, 0, 1, 2, 3, 42],
                    cursor: None,
                }))
            }
        }

        let polls = Arc::new(AtomicUsize::new(0));
        let produce = Arc::new(AtomicBool::new(true));
        let capture = AsyncVideoCapture::new(
            Box::new(MockCaptureSession {
                polls: Arc::clone(&polls),
                produce: Arc::clone(&produce),
            }),
            Arc::new(AtomicU64::new(2_000_000)),
        );
        capture.set_active(true);

        // Wait briefly for the background worker to produce and convert a frame.
        let deadline = Instant::now() + Duration::from_secs(1);
        let frame = loop {
            if let Some(f) = capture.try_take_frame() {
                break f;
            }
            assert!(Instant::now() < deadline, "timed out waiting for async capture frame");
            thread::sleep(Duration::from_millis(2));
        };

        assert_eq!((frame.width, frame.height), (2, 1));
        assert!(frame.is_bgra, "BGRA capture frames must pass through zero-copy for native GPU upload");
        assert_eq!(frame.data.len(), 8);
        assert_eq!(frame.data[0], 10);
        assert_eq!(frame.data[1], 20);
        assert_eq!(&frame.data[4..8], &[1, 2, 3, 42]);

        // Allow multiple unread frames to overwrite the mailbox, then pause production
        // so we can deterministically verify single-slot overwrite (no queue buildup).
        let target_polls = polls.load(Ordering::Relaxed) + 3;
        let overwrite_deadline = Instant::now() + Duration::from_secs(1);
        while polls.load(Ordering::Relaxed) < target_polls {
            assert!(
                Instant::now() < overwrite_deadline,
                "timed out waiting for background capture overwrites"
            );
            thread::sleep(Duration::from_millis(4));
        }
        produce.store(false, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(24));

        assert!(capture.try_take_frame().is_some());
        assert!(
            capture.try_take_frame().is_none(),
            "single-slot mailbox must immediately empty after take (no frame queue buildup)"
        );

        // Resume polling, drop AsyncVideoCapture, and verify the worker stops cleanly.
        produce.store(true, Ordering::SeqCst);
        drop(capture);
        let count_after_drop = polls.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            polls.load(Ordering::SeqCst),
            count_after_drop,
            "capture worker must stop polling once AsyncVideoCapture is dropped"
        );
    }

    #[test]
    fn async_video_capture_parks_while_inactive_resumes_on_activate_and_drops_instantly() {
        use std::sync::atomic::AtomicUsize;
        use robs_capture::{
            CapturePixelFormat, CaptureResult, CaptureStatus, CapturedVideoFrame,
        };
        use robs_core::{ColorRange, ColorSpace};

        struct ParkedCheckSession {
            polls: Arc<AtomicUsize>,
        }

        impl VideoCaptureSession for ParkedCheckSession {
            fn status(&self) -> CaptureStatus {
                CaptureStatus::Active
            }

            fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
                Ok(())
            }

            fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
                let n = self.polls.fetch_add(1, Ordering::SeqCst) as u8;
                Ok(Some(CapturedVideoFrame {
                    timestamp_ns: u64::from(n) * 16_000_000,
                    width: 1,
                    height: 1,
                    format: CapturePixelFormat::Bgra8,
                    color_space: ColorSpace::Srgb,
                    color_range: ColorRange::Full,
                    data: vec![0, 128, 255, 255],
                    cursor: None,
                }))
            }
        }

        // 1. Newly spawned worker must start parked (0 polls) and drop instantaneously.
        let never_active_polls = Arc::new(AtomicUsize::new(0));
        let parked_capture = AsyncVideoCapture::new(
            Box::new(ParkedCheckSession {
                polls: Arc::clone(&never_active_polls),
            }),
            Arc::new(AtomicU64::new(2_000_000)),
        );
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            never_active_polls.load(Ordering::SeqCst),
            0,
            "inactive AsyncVideoCapture must stay parked with 0 polls"
        );
        assert!(parked_capture.try_take_frame().is_none());

        let drop_parked_start = Instant::now();
        drop(parked_capture);
        assert!(
            drop_parked_start.elapsed() < Duration::from_millis(200),
            "dropping a parked AsyncVideoCapture took {:?}, expected instantaneous wakeup",
            drop_parked_start.elapsed()
        );
        assert_eq!(never_active_polls.load(Ordering::SeqCst), 0);

        // 2. Activating resumes polling immediately; deactivating re-parks cleanly.
        let polls = Arc::new(AtomicUsize::new(0));
        let capture = AsyncVideoCapture::new(
            Box::new(ParkedCheckSession {
                polls: Arc::clone(&polls),
            }),
            Arc::new(AtomicU64::new(2_000_000)),
        );
        thread::sleep(Duration::from_millis(50));
        assert_eq!(polls.load(Ordering::SeqCst), 0);

        let activate_start = Instant::now();
        capture.set_active(true);
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if capture.try_take_frame().is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for activated AsyncVideoCapture frame"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            activate_start.elapsed() < Duration::from_millis(500),
            "expected rapid resume after set_active(true), took {:?}",
            activate_start.elapsed()
        );
        assert!(polls.load(Ordering::SeqCst) >= 1);

        // Park again and verify polling ceases completely.
        capture.set_active(false);
        thread::sleep(Duration::from_millis(25));
        let paused_polls = polls.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            polls.load(Ordering::SeqCst),
            paused_polls,
            "re-parked AsyncVideoCapture must perform 0 further polls"
        );

        let drop_start = Instant::now();
        drop(capture);
        assert!(
            drop_start.elapsed() < Duration::from_millis(200),
            "dropping re-parked AsyncVideoCapture took {:?}",
            drop_start.elapsed()
        );
    }

    #[test]
    fn lazy_opens_video_captures_only_for_active_scenes_and_parks_on_scene_switch() {
        use std::sync::atomic::AtomicUsize;
        use robs_capture::{
            CapturePixelFormat, CaptureResult, CaptureStatus, CapturedVideoFrame,
        };
        use robs_core::{ColorRange, ColorSpace};

        struct SceneMockCapture {
            polls: Arc<AtomicUsize>,
        }

        impl VideoCaptureSession for SceneMockCapture {
            fn status(&self) -> CaptureStatus {
                CaptureStatus::Active
            }

            fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
                Ok(())
            }

            fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(CapturedVideoFrame {
                    timestamp_ns: 0,
                    width: 2,
                    height: 2,
                    format: CapturePixelFormat::Bgra8,
                    color_space: ColorSpace::Srgb,
                    color_range: ColorRange::Full,
                    data: vec![255; 16],
                    cursor: None,
                }))
            }
        }

        let dir = temp_config_dir("lazy_capture_parking");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        // Create an inactive second scene containing a display_capture source and save.
        let (scene1_id, scene2_id, disp_id) = {
            let mut eng = rt.engine.write();
            let s1 = eng.collection.current_scene.expect("initial scene");
            let s2 = eng.create_scene("Game Capture Scene").expect("create scene 2");
            let d_id = eng
                .create_source(
                    "display_capture",
                    "Inactive Monitor",
                    SourceKind::Input,
                    SourceCaps::VIDEO | SourceCaps::ASYNC,
                )
                .expect("create display_capture");
            eng.add_source_to_scene(s2, d_id)
                .expect("add display_capture to inactive scene");
            (s1, s2, d_id)
        };
        rt.save_all().expect("save_all");
        rt.shutdown();

        // Reloading from disk must NOT eagerly open display_capture for inactive scene 2.
        let mut rt2 = StudioRuntime::new_with_config_dir(dir.clone());
        assert!(
            !rt2.video_captures.contains_key(&disp_id),
            "rebuild_all_runtimes must not eagerly open video captures for inactive scenes"
        );
        rt2.tick_and_render(1.0 / 60.0, None);
        assert!(
            !rt2.video_captures.contains_key(&disp_id),
            "tick_and_render must not open video captures while their scene is inactive"
        );

        // Verify scene-switch activation and parking deterministically with a mock capture.
        let mock_polls = Arc::new(AtomicUsize::new(0));
        rt2.video_captures.insert(
            disp_id,
            AsyncVideoCapture::new(
                Box::new(SceneMockCapture {
                    polls: Arc::clone(&mock_polls),
                }),
                Arc::clone(&rt2.capture_target_period_ns),
            ),
        );

        // While Scene 1 is active, Scene 2's capture stays parked (0 polls).
        rt2.tick_and_render(1.0 / 60.0, None);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(
            mock_polls.load(Ordering::SeqCst),
            0,
            "inactive scene capture must stay parked"
        );

        // Switch to Scene 2 (instant Cut) -> tick_and_render immediately activates its capture worker.
        {
            let mut eng = rt2.engine.write();
            eng.collection.transition_duration_ms = 0;
            eng.set_program_scene(scene2_id)
                .expect("switch to scene 2");
            eng.active_transition = None;
        }
        rt2.tick_and_render(1.0 / 60.0, None);
        let deadline = Instant::now() + Duration::from_secs(1);
        while mock_polls.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for scene 2 capture worker to activate"
            );
            thread::sleep(Duration::from_millis(4));
        }

        // Switch back to Scene 1 -> tick_and_render immediately parks Scene 2's capture worker.
        {
            let mut eng = rt2.engine.write();
            eng.set_program_scene(scene1_id)
                .expect("switch back to scene 1");
            eng.active_transition = None;
        }
        rt2.tick_and_render(1.0 / 60.0, None);
        thread::sleep(Duration::from_millis(25));
        let parked_count = mock_polls.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            mock_polls.load(Ordering::SeqCst),
            parked_count,
            "capture worker must immediately park when switching away from its scene"
        );

        // Remove the mock capture and verify lazy-open triggers when switching to Scene 2.
        rt2.video_captures.remove(&disp_id);
        rt2.video_capture_attempted.clear();
        {
            let mut eng = rt2.engine.write();
            eng.set_program_scene(scene2_id)
                .expect("switch to scene 2 for lazy open");
            eng.active_transition = None;
        }
        rt2.tick_and_render(1.0 / 60.0, None);
        assert!(
            rt2.video_capture_attempted.contains(&disp_id)
                || rt2.video_captures.contains_key(&disp_id),
            "switching to scene 2 must lazy-open its display_capture source"
        );

        rt2.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_sysinfo_monitor_populates_off_thread_and_stops_immediately() {
        let mut monitor = AsyncSysinfoMonitor::spawn();

        let deadline = Instant::now() + Duration::from_secs(3);
        let (cpu, mem) = loop {
            if let Some((c, m)) = monitor.try_read() {
                if m > 0.0 {
                    break (c, m);
                }
            }
            if Instant::now() >= deadline {
                break monitor.try_read().unwrap_or((0.0, 0.0));
            }
            thread::sleep(Duration::from_millis(10));
        };

        assert!((0.0..=100.0).contains(&cpu), "cpu out of bounds: {cpu}");
        assert!(mem >= 0.0, "memory usage must be non-negative: {mem}");

        // Stopping must wake the 2-second Condvar wait immediately rather than sleeping 2s.
        let stop_start = Instant::now();
        monitor.stop();
        assert!(
            stop_start.elapsed() < Duration::from_millis(500),
            "sysinfo monitor stop took {:?}, expected immediate wakeup",
            stop_start.elapsed()
        );
    }

    #[test]
    fn tick_and_render_skips_inactive_and_hidden_video_sources_while_ticking_audio() {
        use std::sync::atomic::AtomicUsize;
        use robs_core::{ActiveTransition, PropertySchema};
        use robs_sources::{SourceAudioPacket, VideoFrameRgba};

        struct CountingMockSource {
            caps: SourceCaps,
            ticks: Arc<AtomicUsize>,
            frame: VideoFrameRgba,
        }

        impl CountingMockSource {
            fn new(caps: SourceCaps, ticks: Arc<AtomicUsize>) -> Self {
                Self {
                    caps,
                    ticks,
                    frame: VideoFrameRgba::new_zeroed(4, 4, 1),
                }
            }
        }

        impl SourceRuntime for CountingMockSource {
            fn type_id(&self) -> &'static str {
                "counting_mock"
            }

            fn display_name(&self) -> &'static str {
                "Counting Mock"
            }

            fn caps(&self) -> SourceCaps {
                self.caps
            }

            fn property_schema(&self) -> PropertySchema {
                PropertySchema::default()
            }

            fn default_settings(&self) -> Settings {
                Settings::new()
            }

            fn apply_settings(&mut self, _settings: &Settings) {}

            fn tick(&mut self, _dt_sec: f32) {
                self.ticks.fetch_add(1, Ordering::Relaxed);
                self.frame.generation = self.frame.generation.saturating_add(1);
            }

            fn video_frame(&self) -> Option<&VideoFrameRgba> {
                if self.caps.contains(SourceCaps::VIDEO) {
                    Some(&self.frame)
                } else {
                    None
                }
            }

            fn drain_audio(&mut self) -> Vec<SourceAudioPacket> {
                Vec::new()
            }
        }

        let dir = temp_config_dir("active_scene_culling");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        let active_vis_ticks = Arc::new(AtomicUsize::new(0));
        let active_hid_ticks = Arc::new(AtomicUsize::new(0));
        let inactive_vid_ticks = Arc::new(AtomicUsize::new(0));
        let inactive_aud_ticks = Arc::new(AtomicUsize::new(0));

        let (prog_scene_id, brb_scene_id, active_vis_id, active_hid_id, inactive_vid_id, inactive_aud_id) = {
            let mut eng = rt.engine.write();
            let prog_id = eng.collection.current_scene.expect("program scene");
            let brb_id = eng.create_scene("BRB").expect("create BRB scene");

            let vis_id = eng
                .create_source("counting_mock", "ProgVisible", SourceKind::Input, SourceCaps::VIDEO)
                .expect("create visible video source");
            eng.add_source_to_scene(prog_id, vis_id).expect("add to program");

            let hid_id = eng
                .create_source("counting_mock", "ProgHidden", SourceKind::Input, SourceCaps::VIDEO)
                .expect("create hidden video source");
            let hid_item = eng.add_source_to_scene(prog_id, hid_id).expect("add hidden to program");
            eng.set_item_visible(prog_id, hid_item, false)
                .expect("hide item");

            let brb_vid_id = eng
                .create_source("counting_mock", "BrbVideo", SourceKind::Input, SourceCaps::VIDEO)
                .expect("create BRB video source");
            eng.add_source_to_scene(brb_id, brb_vid_id)
                .expect("add BRB video");

            let brb_aud_id = eng
                .create_source(
                    "counting_mock",
                    "BrbAudio",
                    SourceKind::Input,
                    SourceCaps::VIDEO | SourceCaps::AUDIO,
                )
                .expect("create BRB audio+video source");
            eng.add_source_to_scene(brb_id, brb_aud_id)
                .expect("add BRB audio");

            (prog_id, brb_id, vis_id, hid_id, brb_vid_id, brb_aud_id)
        };

        rt.source_runtimes.insert(
            active_vis_id,
            Box::new(CountingMockSource::new(
                SourceCaps::VIDEO,
                Arc::clone(&active_vis_ticks),
            )),
        );
        rt.source_runtimes.insert(
            active_hid_id,
            Box::new(CountingMockSource::new(
                SourceCaps::VIDEO,
                Arc::clone(&active_hid_ticks),
            )),
        );
        rt.source_runtimes.insert(
            inactive_vid_id,
            Box::new(CountingMockSource::new(
                SourceCaps::VIDEO,
                Arc::clone(&inactive_vid_ticks),
            )),
        );
        rt.source_runtimes.insert(
            inactive_aud_id,
            Box::new(CountingMockSource::new(
                SourceCaps::VIDEO | SourceCaps::AUDIO,
                Arc::clone(&inactive_aud_ticks),
            )),
        );

        // 1. Standard mode (Studio Mode off): only Program visible video + audio sources tick.
        for _ in 0..5 {
            rt.tick_and_render(1.0 / 60.0, None);
        }
        assert_eq!(active_vis_ticks.load(Ordering::Relaxed), 5);
        assert_eq!(active_hid_ticks.load(Ordering::Relaxed), 0);
        assert_eq!(inactive_vid_ticks.load(Ordering::Relaxed), 0);
        assert_eq!(inactive_aud_ticks.load(Ordering::Relaxed), 5);

        // 2. Studio Mode on with BRB in Preview: BRB video source now ticks alongside Program.
        {
            let mut eng = rt.engine.write();
            eng.set_studio_mode(true);
            eng.set_preview_scene(brb_scene_id)
                .expect("set BRB as preview");
        }
        for _ in 0..3 {
            rt.tick_and_render(1.0 / 60.0, None);
        }
        assert_eq!(active_vis_ticks.load(Ordering::Relaxed), 8);
        assert_eq!(active_hid_ticks.load(Ordering::Relaxed), 0);
        assert_eq!(inactive_vid_ticks.load(Ordering::Relaxed), 3);
        assert_eq!(inactive_aud_ticks.load(Ordering::Relaxed), 8);

        // 3. Studio Mode off + active Transition from Program -> BRB: both endpoints tick.
        {
            let mut eng = rt.engine.write();
            eng.set_studio_mode(false);
            let tr_id = eng
                .collection
                .current_transition
                .expect("default transition");
            eng.active_transition = Some(ActiveTransition::new_auto(
                tr_id,
                prog_scene_id,
                brb_scene_id,
                500,
            ));
        }
        for _ in 0..2 {
            rt.tick_and_render(1.0 / 60.0, None);
        }
        assert_eq!(active_vis_ticks.load(Ordering::Relaxed), 10);
        assert_eq!(active_hid_ticks.load(Ordering::Relaxed), 0);
        assert_eq!(inactive_vid_ticks.load(Ordering::Relaxed), 5);
        assert_eq!(inactive_aud_ticks.load(Ordering::Relaxed), 10);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn obs_capture_parity_sources_and_native_key_resolution() {
        use robs_capture::{SYNTH_DISPLAY_ID, SYNTH_WINDOW_ID, SyntheticCaptureBackend};

        let dir = temp_config_dir("obs_capture_parity");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
        rt.capture_backend = Box::new(SyntheticCaptureBackend::new());

        // Create a second scene so nested `"scene"` source can link to it.
        let other_scene_id = {
            let mut eng = rt.engine.write();
            eng.create_scene("Overlay Scene").expect("create second scene")
        };

        // 1. Nested Scene source links existing scene as SourceKind::Scene.
        let nested_src_id = rt
            .create_and_add_source("scene", "Overlay Scene")
            .expect("create nested scene source");
        assert_eq!(nested_src_id.as_uuid(), other_scene_id.as_uuid());
        {
            let eng = rt.engine.read();
            let rec = eng.get_source(nested_src_id).expect("nested scene record");
            assert_eq!(rec.kind, SourceKind::Scene);
            assert_eq!(rec.type_id, "scene");
        }

        // 2. Empty Group source adds a group item (`group_children == Some([])`) to active scene.
        let group_src_id = rt
            .create_and_add_source("group", "HUD Group")
            .expect("create group source");
        {
            let eng = rt.engine.read();
            let rec = eng.get_source(group_src_id).expect("group record");
            assert_eq!(rec.kind, SourceKind::Group);
            let scene = eng.program_scene().expect("program scene");
            let item = scene
                .items
                .iter()
                .find(|i| i.source_id == group_src_id)
                .expect("group item in scene");
            assert!(item.is_group());
            assert!(item.group_children.as_ref().unwrap().is_empty());
        }

        // 3. Game Capture with `window` mode + `capture_audio: true` opens both video & companion audio!
        let game_id = rt
            .create_and_add_source("game_capture", "Game")
            .expect("create game_capture");
        {
            let mut eng = rt.engine.write();
            let rec = eng.get_source_mut(game_id).unwrap();
            rec.settings.set_str("capture_mode", "window");
            rec.settings.set_str("window", SYNTH_WINDOW_ID);
            rec.settings.set_bool("capture_audio", true);
            rec.settings.set_bool("cursor", false);
        }
        rt.sync_source_settings(game_id);
        assert!(rt.video_captures.contains_key(&game_id));
        assert!(rt.audio_captures.contains_key(&game_id));
        assert!(rt.engine.read().get_source(game_id).unwrap().has_audio());

        // 4. Process Audio Capture opens directly into `audio_captures`.
        let proc_audio_id = rt
            .create_and_add_source("process_audio_capture", "Game Audio")
            .expect("create process_audio_capture");
        assert!(rt.audio_captures.contains_key(&proc_audio_id));

        // 5. Display, Window, Camera, and Browser sources instantiate cleanly with OBS native keys.
        let disp_id = rt
            .create_and_add_source("display_capture", "Main Monitor")
            .expect("create display_capture");
        assert_eq!(
            rt.engine
                .read()
                .get_source(disp_id)
                .unwrap()
                .settings
                .get_str("monitor_id"),
            SYNTH_DISPLAY_ID
        );
        assert!(rt.video_captures.contains_key(&disp_id));

        let win_id = rt
            .create_and_add_source("window_capture", "App Window")
            .expect("create window_capture");
        assert!(rt.video_captures.contains_key(&win_id));

        let cam_id = rt
            .create_and_add_source("camera_capture", "Webcam")
            .expect("create camera_capture");
        assert!(rt.video_captures.contains_key(&cam_id));

        let browser_id = rt
            .create_and_add_source("browser_source", "Alerts")
            .expect("create browser_source");
        {
            let mut eng = rt.engine.write();
            let rec = eng.get_source_mut(browser_id).unwrap();
            rec.settings.set_i64("width", 1024);
            rec.settings.set_i64("height", 512);
            rec.settings.set_bool("reroute_audio", true);
        }
        rt.sync_source_settings(browser_id);
        {
            let eng = rt.engine.read();
            let rec = eng.get_source(browser_id).unwrap();
            assert_eq!((rec.width, rec.height), (1024, 512));
            assert!(rec.has_audio());
        }

        // Verify OBS native key precedence over legacy fallback.
        let mut s = Settings::new();
        s.set_str("target_id", "legacy");
        assert_eq!(resolve_setting_str(&s, "window", "target_id"), "legacy");
        s.set_str("window", "obs_native");
        assert_eq!(resolve_setting_str(&s, "window", "target_id"), "obs_native");
        s.set_bool("capture_cursor", false);
        assert!(!resolve_cursor_bool(&s, true));
        s.set_bool("cursor", true);
        assert!(resolve_cursor_bool(&s, false));

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_showing_lifecycle_tracks_visibility_transitions_without_spam() {
        use robs_core::PropertySchema;
        use robs_sources::{SourceAudioPacket, VideoFrameRgba};

        struct ShowingSpySource {
            events: Arc<Mutex<Vec<bool>>>,
            frame: VideoFrameRgba,
        }

        impl SourceRuntime for ShowingSpySource {
            fn type_id(&self) -> &'static str {
                "showing_spy"
            }
            fn display_name(&self) -> &'static str {
                "Showing Spy"
            }
            fn caps(&self) -> SourceCaps {
                SourceCaps::VIDEO
            }
            fn property_schema(&self) -> PropertySchema {
                PropertySchema::default()
            }
            fn default_settings(&self) -> Settings {
                Settings::new()
            }
            fn apply_settings(&mut self, _settings: &Settings) {}
            fn tick(&mut self, _dt_sec: f32) {}
            fn video_frame(&self) -> Option<&VideoFrameRgba> {
                Some(&self.frame)
            }
            fn drain_audio(&mut self) -> Vec<SourceAudioPacket> {
                Vec::new()
            }
            fn set_showing(&mut self, showing: bool) {
                self.events.lock().push(showing);
            }
        }

        let dir = temp_config_dir("set_showing_lifecycle");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
        let events = Arc::new(Mutex::new(Vec::new()));

        let (scene_id, src_id, item_id) = {
            let mut eng = rt.engine.write();
            let s_id = eng.collection.current_scene.expect("active scene");
            let id = eng
                .create_source("showing_spy", "Spy", SourceKind::Input, SourceCaps::VIDEO)
                .expect("create spy");
            let item = eng.add_source_to_scene(s_id, id).expect("add spy");
            (s_id, id, item)
        };
        rt.source_runtimes.insert(
            src_id,
            Box::new(ShowingSpySource {
                events: Arc::clone(&events),
                frame: VideoFrameRgba::new_zeroed(4, 4, 1),
            }),
        );

        // Multiple ticks while visible -> single `set_showing(true)`.
        rt.tick_and_render(1.0 / 60.0, None);
        rt.tick_and_render(1.0 / 60.0, None);
        assert_eq!(*events.lock(), vec![true]);

        // Hide item -> single `set_showing(false)`.
        rt.engine
            .write()
            .set_item_visible(scene_id, item_id, false)
            .expect("hide");
        rt.tick_and_render(1.0 / 60.0, None);
        rt.tick_and_render(1.0 / 60.0, None);
        assert_eq!(*events.lock(), vec![true, false]);

        // Show item again -> `set_showing(true)`.
        rt.engine
            .write()
            .set_item_visible(scene_id, item_id, true)
            .expect("show");
        rt.tick_and_render(1.0 / 60.0, None);
        assert_eq!(*events.lock(), vec![true, false, true]);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_and_slideshow_transport_helpers_control_playback() {
        let dir = temp_config_dir("media_transport");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        // Unknown source returns default transport status safely.
        assert_eq!(rt.media_status(SourceId::new()), MediaTransportStatus::default());

        // Create a slideshow with two generated PNG files.
        let img1 = dir.join("slide1.png");
        let img2 = dir.join("slide2.png");
        save_rgba_png(&img1, 4, 4, vec![255; 64]).expect("write slide1");
        save_rgba_png(&img2, 4, 4, vec![128; 64]).expect("write slide2");

        let slide_id = rt
            .create_and_add_source("slideshow", "Slides")
            .expect("create slideshow");
        {
            let mut eng = rt.engine.write();
            let rec = eng.get_source_mut(slide_id).unwrap();
            rec.settings.set_value(
                "files",
                serde_json::json!([img1.display().to_string(), img2.display().to_string()]),
            );
            rec.settings.set_str("transition", "cut");
        }
        rt.sync_source_settings(slide_id);

        let st0 = rt.media_status(slide_id);
        assert_eq!(st0.slide_status, Some((0, 2)));
        assert!(st0.is_playing);

        rt.media_pause(slide_id);
        assert!(!rt.media_status(slide_id).is_playing);

        rt.media_play(slide_id);
        assert!(rt.media_status(slide_id).is_playing);

        rt.media_next(slide_id);
        assert_eq!(rt.media_status(slide_id).slide_status, Some((1, 2)));

        rt.media_previous(slide_id);
        assert_eq!(rt.media_status(slide_id).slide_status, Some((0, 2)));

        rt.media_stop(slide_id);
        assert!(!rt.media_status(slide_id).is_playing);

        rt.media_restart(slide_id);
        assert!(rt.media_status(slide_id).is_playing);

        // Exercise media_source seek & play/pause helpers.
        let media_id = rt
            .create_and_add_source("media_source", "Clip")
            .expect("create media_source");
        rt.media_seek_ms(media_id, 500);
        rt.media_pause(media_id);
        rt.media_play(media_id);
        rt.media_stop(media_id);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_profile_and_collection_management_lifecycle() {
        let dir = temp_config_dir("profiles_collections");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
        rt.save_all().expect("initial save_all");

        assert_eq!(rt.active_profile_dir(), dir.join("profiles"));
        assert_eq!(rt.recordings_dir(), dir.join("recordings"));

        // Last remaining profile/collection cannot be removed.
        assert!(rt.remove_current_profile().is_err());
        assert!(rt.remove_current_collection().is_err());

        // Profiles: create fresh, duplicate, rename, switch, remove.
        {
            let mut eng = rt.engine.write();
            eng.profile.simple_output.video_bitrate_kbps = 7500;
        }
        rt.create_profile("Gaming", true)
            .expect("duplicate profile");
        assert_eq!(rt.engine.read().profile.name, "Gaming");
        assert_eq!(rt.engine.read().profile.simple_output.video_bitrate_kbps, 7500);

        rt.create_profile("Podcast", false)
            .expect("fresh profile");
        assert_eq!(rt.engine.read().profile.name, "Podcast");
        assert_eq!(rt.engine.read().profile.simple_output.video_bitrate_kbps, 6000);
        assert_eq!(rt.list_profiles().len(), 3);

        rt.rename_current_profile("Audio Only")
            .expect("rename profile");
        assert_eq!(rt.engine.read().profile.name, "Audio Only");
        assert!(rt.list_profiles().contains(&"Audio Only".to_owned()));

        rt.switch_profile("Gaming").expect("switch to Gaming");
        assert_eq!(rt.engine.read().profile.name, "Gaming");

        rt.remove_current_profile().expect("remove Gaming");
        assert!(!rt.list_profiles().contains(&"Gaming".to_owned()));

        // Scene Collections: create duplicate, create fresh, rename, switch, remove.
        let initial_col = rt.engine.read().collection.name.clone();
        rt.create_scene_collection("Stream Setup", true)
            .expect("duplicate collection");
        assert_eq!(rt.engine.read().collection.name, "Stream Setup");
        assert_eq!(rt.engine.read().collection.sources.len(), 2);

        rt.create_scene_collection("Clean Slate", false)
            .expect("fresh collection");
        assert_eq!(rt.engine.read().collection.name, "Clean Slate");
        assert_eq!(rt.engine.read().collection.sources.len(), 0);
        assert_eq!(rt.list_scene_collections().len(), 3);

        rt.rename_current_collection("Minimal")
            .expect("rename collection");
        assert_eq!(rt.engine.read().collection.name, "Minimal");

        rt.switch_scene_collection(&initial_col)
            .expect("switch back to initial collection");
        assert_eq!(rt.engine.read().collection.name, initial_col);

        rt.remove_current_collection()
            .expect("remove initial collection");
        assert_eq!(rt.list_scene_collections().len(), 2);

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_missing_files_screenshots_color_tag_and_flv_remux() {
        let dir = temp_config_dir("missing_shots_remux");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        let existing = dir.join("exists.png");
        save_rgba_png(&existing, 4, 4, vec![255; 64]).expect("write existing png");
        let missing_img = dir.join("missing_banner.png").display().to_string();
        let missing_vid = dir.join("missing_intro.mp4").display().to_string();

        let img_id = rt
            .create_and_add_source("image_source", "Banner")
            .expect("create image");
        let med_id = rt
            .create_and_add_source("media_source", "Intro")
            .expect("create media");
        let url_med_id = rt
            .create_and_add_source("media_source", "StreamURL")
            .expect("create url media");
        {
            let mut eng = rt.engine.write();
            eng.get_source_mut(img_id)
                .unwrap()
                .settings
                .set_str("file", &missing_img);
            eng.get_source_mut(med_id)
                .unwrap()
                .settings
                .set_str("local_file", &missing_vid);
            eng.get_source_mut(url_med_id)
                .unwrap()
                .settings
                .set_str("local_file", "https://example.com/live.m3u8");
        }

        let missing = rt.find_missing_files();
        assert_eq!(missing.len(), 2);
        assert!(missing.iter().any(|(n, _, p)| n == "Banner" && p == &missing_img));
        assert!(missing.iter().any(|(n, _, p)| n == "Intro" && p == &missing_vid));

        // Color tag update with undo support.
        let (scene_id, item_id, pattern_id) = {
            let eng = rt.engine.read();
            let s = eng.program_scene().unwrap();
            let p_id = eng
                .collection
                .sources
                .iter()
                .find(|src| src.type_id == "test_pattern")
                .unwrap()
                .id;
            (s.id, s.items[0].id, p_id)
        };
        rt.set_source_color_tag(scene_id, item_id, Some([255, 64, 64, 255]));
        assert_eq!(
            rt.engine
                .read()
                .get_scene(scene_id)
                .unwrap()
                .get_item(item_id)
                .unwrap()
                .color_tag,
            Some([255, 64, 64, 255])
        );

        // Preview & source screenshots produce valid PNG files.
        let prev_shot = rt
            .save_preview_screenshot()
            .expect("save preview screenshot");
        assert!(prev_shot.is_file());
        let decoded_prev = image::open(&prev_shot).expect("decode preview PNG");
        assert!(decoded_prev.width() > 0 && decoded_prev.height() > 0);

        let src_shot = rt
            .save_source_screenshot(pattern_id)
            .expect("save source screenshot");
        assert!(src_shot.is_file());
        let decoded_src = image::open(&src_shot).expect("decode source PNG");
        assert_eq!((decoded_src.width(), decoded_src.height()), (1280, 720));

        // Record a real FLV and remux it to finalized MP4 via pure-Rust HybridMp4Muxer!
        rt.engine.write().profile.simple_output.recording_format = "flv".to_owned();
        let flv_path = rt.start_recording().expect("start flv recording");
        for _ in 0..6 {
            rt.tick_and_render(1.0 / 30.0, None);
        }
        let _ = rt.stop_recording().expect("stop flv recording");
        assert!(flv_path.is_file());

        let remux_mp4 = dir.join("remuxed_out.mp4");
        let summary = rt
            .remux_recording_to_mp4(&flv_path, &remux_mp4)
            .expect("remux FLV -> MP4");
        assert!(summary.contains("Remuxed FLV"));
        let mp4_bytes = fs::read(&remux_mp4).expect("read remuxed mp4");
        assert!(mp4_bytes.len() > 64);
        assert_eq!(&mp4_bytes[4..8], b"ftyp");

        // Error cases for remuxing.
        assert!(rt.remux_recording_to_mp4(&remux_mp4, &remux_mp4).is_err());
        assert!(
            rt.remux_recording_to_mp4(&dir.join("nope.flv"), &dir.join("out2.mp4"))
                .is_err()
        );

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_streaming_automation_and_tick_tools_output_timer_and_scene_switcher() {
        let dir = temp_config_dir("tools_and_automation");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());

        let (scene1_id, scene2_id) = {
            let mut eng = rt.engine.write();
            let s1 = eng.collection.current_scene.unwrap();
            let s2 = eng.create_scene("Game Scene").expect("create Game Scene");
            eng.collection.transition_duration_ms = 0;
            eng.profile.stream.service = "Twitch".to_owned();
            eng.profile.stream.stream_key = "live_key_xyz".to_owned();
            eng.global.record_when_streaming = true;
            eng.global.keep_recording_when_stream_stops = false;
            eng.global.replay_buffer_while_streaming = true;
            eng.global.keep_replay_buffer_stream_stops = true;
            (s1, s2)
        };

        // Starting stream auto-starts recording & replay buffer.
        assert!(rt.toggle_streaming().expect("start stream"));
        assert!(rt.engine.read().streaming);
        assert!(rt.engine.read().recording);
        assert!(rt.engine.read().replay_buffer_active);

        // Stopping stream stops recording (keep=false) but keeps replay buffer (keep=true).
        assert!(!rt.toggle_streaming().expect("stop stream"));
        assert!(!rt.engine.read().streaming);
        assert!(!rt.engine.read().recording);
        assert!(rt.engine.read().replay_buffer_active);
        rt.toggle_replay_buffer();

        // Output Timer: auto-start + pause-with-record + countdown expiration.
        let mut ui = UiState::new(egui_dock::DockState::new(vec![crate::state::DockKind::Scenes]));
        ui.output_timer.record_enabled = true;
        ui.output_timer.record_secs = 2;
        ui.output_timer.auto_start_record = true;
        ui.output_timer.pause_with_record = true;

        let _ = rt.start_recording().expect("start rec for timer");
        rt.tick_tools(0.5, &mut ui);
        assert!((ui.output_timer.record_remaining_secs.unwrap() - 1.5).abs() < 1e-4);

        // Pausing recording freezes countdown when `pause_with_record` is true.
        rt.toggle_pause_recording();
        rt.tick_tools(0.5, &mut ui);
        assert!((ui.output_timer.record_remaining_secs.unwrap() - 1.5).abs() < 1e-4);

        // Resuming recording lets countdown reach 0 and auto-stop recording.
        rt.toggle_pause_recording();
        rt.tick_tools(1.0, &mut ui);
        rt.tick_tools(0.6, &mut ui);
        assert!(!rt.engine.read().recording);
        assert!(ui.output_timer.record_remaining_secs.is_none());

        // Automatic Scene Switcher rule matching + fallback default scene.
        ui.scene_switcher.active = true;
        ui.scene_switcher
            .rules
            .push(("Cyberpunk".to_owned(), "Game Scene".to_owned()));
        ui.scene_switcher.default_scene = Some("Scene".to_owned());

        rt.apply_scene_switcher_title("Cyberpunk 2077 (DX12)", &mut ui.scene_switcher);
        assert_eq!(rt.engine.read().collection.current_scene, Some(scene2_id));
        assert_eq!(ui.scene_switcher.last_matched_title, "Cyberpunk 2077 (DX12)");

        rt.apply_scene_switcher_title("Desktop - Notepad", &mut ui.scene_switcher);
        assert_eq!(rt.engine.read().collection.current_scene, Some(scene1_id));

        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_audio_devices_sync_bidirectional_and_inactive_audio_is_drained_without_mixing() {
        use robs_capture::{
            SYNTH_DESKTOP_ID, SYNTH_MIC_ID, SYNTH_WINDOW_ID, SyntheticCaptureBackend,
        };

        let dir = temp_config_dir("global_audio_sync");
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
        rt.capture_backend = Box::new(SyntheticCaptureBackend::new());

        // 1. Seed one tagged global desktop channel, one legacy untagged global mic,
        //    one legacy game_capture with `capture_audio: true` (lacking SourceCaps::AUDIO),
        //    and one browser_source with `reroute_audio: false` (having stale SourceCaps::AUDIO).
        let (scene1_id, scene2_id, game_id, browser_id, inactive_tone_id) = {
            let mut eng = rt.engine.write();
            let s1 = eng.collection.current_scene.unwrap();
            let s2 = eng.create_scene("Inactive Audio Scene").unwrap();

            let mut d1 = SourceRecord::new(
                "audio_output_capture",
                "Desktop Audio",
                SourceKind::Input,
                SourceCaps::AUDIO,
            );
            d1.settings.set_str("obs_global_channel", "DesktopAudioDevice1");
            d1.settings.set_str("device_id", SYNTH_DESKTOP_ID);
            eng.collection.sources.push(d1);

            let mut m1 = SourceRecord::new(
                "audio_input_capture",
                "Mic/Aux",
                SourceKind::Input,
                SourceCaps::AUDIO,
            );
            // Intentionally omit `obs_global_channel` to test legacy collection fallback.
            m1.settings.set_str("device_id", "");
            eng.collection.sources.push(m1);

            let g_id = eng
                .create_source("game_capture", "Game", SourceKind::Input, SourceCaps::VIDEO)
                .unwrap();
            {
                let g_rec = eng.get_source_mut(g_id).unwrap();
                g_rec.settings.set_str("window", SYNTH_WINDOW_ID);
                g_rec.settings.set_bool("capture_audio", true);
            }
            eng.add_source_to_scene(s2, g_id).unwrap();

            let b_id = eng
                .create_source(
                    "browser_source",
                    "Chat Overlay",
                    SourceKind::Input,
                    SourceCaps::VIDEO | SourceCaps::AUDIO,
                )
                .unwrap();
            eng.get_source_mut(b_id)
                .unwrap()
                .settings
                .set_bool("reroute_audio", false);
            eng.add_source_to_scene(s1, b_id).unwrap();

            // Inactive scene test_pattern with tone_enabled must NOT drive mixer volmeter while inactive.
            let tone_id = eng
                .create_source(
                    "test_pattern",
                    "Inactive Tone",
                    SourceKind::Input,
                    SourceCaps::VIDEO | SourceCaps::AUDIO,
                )
                .unwrap();
            {
                let rec = eng.get_source_mut(tone_id).unwrap();
                rec.settings.set_bool("tone_enabled", true);
                rec.settings.set_f64("tone_volume", 0.5);
            }
            eng.add_source_to_scene(s2, tone_id).unwrap();

            (s1, s2, g_id, b_id, tone_id)
        };

        rt.rebuild_all_runtimes();

        // Check `sync_global_audio_devices_from_collection` populated profile.audio_devices.
        {
            let eng = rt.engine.read();
            assert_eq!(eng.profile.audio_devices.desktop_audio_1, SYNTH_DESKTOP_ID);
            assert_eq!(eng.profile.audio_devices.desktop_audio_2, "disabled");
            assert_eq!(eng.profile.audio_devices.mic_aux_1, "default");
            assert_eq!(eng.profile.audio_devices.mic_aux_2, "disabled");
            assert!(eng.get_source(game_id).unwrap().has_audio());
            assert!(!eng.get_source(browser_id).unwrap().has_audio());
        }
        assert!(rt.audio_captures.contains_key(&game_id));
        assert!(rt.audio_mixer.source_config(game_id).is_some());
        assert!(rt.audio_mixer.source_config(browser_id).is_none());

        // Tick while Scene 1 is active: Inactive Tone in Scene 2 must stay silent in AudioMixer.
        for _ in 0..8 {
            rt.tick_and_render(1.0 / 60.0, None);
        }
        let inactive_snap = rt.volmeter_for(inactive_tone_id);
        let inactive_peak = inactive_snap
            .channels
            .first()
            .map_or(f32::NEG_INFINITY, |c| c.peak_db);
        assert!(
            inactive_peak <= -60.0,
            "inactive scene audio must not mix into AudioMixer, got {inactive_peak} dB"
        );

        // Switch to Scene 2 -> Inactive Tone now actively mixes into AudioMixer.
        {
            let mut eng = rt.engine.write();
            eng.collection.transition_duration_ms = 0;
            eng.set_program_scene(scene2_id).unwrap();
            eng.active_transition = None;
        }
        for _ in 0..8 {
            rt.tick_and_render(1.0 / 60.0, None);
        }
        let active_snap = rt.volmeter_for(inactive_tone_id);
        assert!(
            !active_snap.channels.is_empty() && active_snap.channels[0].peak_db > -60.0,
            "switching to Scene 2 should immediately mix its audio source"
        );

        // 2. Test `apply_global_audio_devices_to_collection`: disable Desktop 1, enable Mic 2.
        {
            let mut eng = rt.engine.write();
            eng.profile.audio_devices.desktop_audio_1 = "disabled".to_owned();
            eng.profile.audio_devices.mic_aux_2 = SYNTH_MIC_ID.to_owned();
        }
        rt.apply_global_audio_devices_to_collection();
        {
            let eng = rt.engine.read();
            assert!(
                !eng.collection
                    .sources
                    .iter()
                    .any(|s| s.settings.get_str("obs_global_channel") == "DesktopAudioDevice1"),
                "disabled DesktopAudioDevice1 should be removed"
            );
            let mic2 = eng
                .collection
                .sources
                .iter()
                .find(|s| s.settings.get_str("obs_global_channel") == "AuxAudioDevice2")
                .expect("AuxAudioDevice2 should be created");
            assert_eq!(mic2.settings.get_str("device_id"), SYNTH_MIC_ID);
            assert!(rt.audio_mixer.source_config(mic2.id).is_some());
            assert!(rt.audio_captures.contains_key(&mic2.id));
        }

        let _ = scene1_id;
        rt.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_persists_across_simulated_reboot_and_recovers_from_backup() {
        let dir = temp_config_dir("reboot_persistence");

        // 1. Create a runtime, deliberately simulate mismatched active_profile / active_collection
        //    names vs loaded profile/collection names, mutate settings, and save.
        {
            let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
            {
                let mut eng = rt.engine.write();
                eng.global.active_profile = "StaleProfileName".to_owned();
                eng.global.active_collection = "StaleCollectionName".to_owned();
                eng.profile.name = "Gaming 240fps".to_owned();
                eng.profile.video.fps_num = 240;
                eng.profile.video.fps_den = 1;
                eng.profile.simple_output.replay_buffer_enabled = true;
                eng.profile.simple_output.replay_buffer_secs = 45;
                eng.collection.name = "Main Setup".to_owned();
                let _ = eng.create_scene("Gameplay");
            }
            let h1 = rt.config_state_hash();
            rt.save_all().expect("first save_all");
            // Second save creates `.bak` files alongside the primary config files.
            rt.engine.write().global.ui.font_scale = 1.25;
            let h2 = rt.config_state_hash();
            assert_ne!(h1, h2, "config_state_hash must change when settings change");
            rt.save_all().expect("second save_all creates backups");
            rt.shutdown();
        }

        // 2. Cold restart ("reboot") from the same config directory must reload exact config.
        {
            let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
            let eng = rt.engine.read();
            assert_eq!(eng.global.active_profile, "Gaming 240fps");
            assert_eq!(eng.global.active_collection, "Main Setup");
            assert_eq!(eng.profile.name, "Gaming 240fps");
            assert_eq!(eng.profile.video.fps_num, 240);
            assert!(eng.profile.simple_output.replay_buffer_enabled);
            assert_eq!(eng.profile.simple_output.replay_buffer_secs, 45);
            assert!((eng.global.ui.font_scale - 1.25).abs() < 1e-4);
            assert!(
                eng.collection.scenes.iter().any(|s| s.name == "Gameplay"),
                "persisted scene must reload after reboot"
            );
            drop(eng);
            rt.shutdown();
        }

        // 3. Simulate torn/corrupted primary files after an abrupt power loss -> `.bak` recovery.
        fs::write(dir.join("global.toml"), "not valid = [ toml").expect("corrupt global");
        fs::write(dir.join("profiles").join("Gaming 240fps.toml"), "[[[broken")
            .expect("corrupt profile");
        fs::write(dir.join("scenes").join("Main Setup.json"), "{truncated")
            .expect("corrupt scene collection");

        {
            let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
            let eng = rt.engine.read();
            assert_eq!(eng.profile.name, "Gaming 240fps");
            assert_eq!(eng.profile.video.fps_num, 240);
            assert!(eng.collection.scenes.iter().any(|s| s.name == "Gameplay"));
            drop(eng);
            rt.shutdown();
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
