//! Clean-room Hybrid Fragmented MP4 / QuickTime MOV muxer (ISO/IEC 14496-12 & QTFF).
//!
//! Mirrors OBS Studio's Hybrid MP4/MOV architecture in pure idiomatic Rust:
//! - Writes a crash-safe fragmented stream (`ftyp` + 16-byte `free` placeholder + initial
//!   fragmented `moov` with `mvex`/`trex` + flushed `moof`/`mdat` pairs on every video keyframe).
//! - On [`HybridMp4Muxer::finalize`], unless [`Mp4Flavor::FragmentedMp4`] is selected, performs
//!   an O(1)-copy **soft-remux**: appends a complete non-fragmented `moov` (with `stts`, signed
//!   v1 `ctts`, `stss`, `stsc`, `stsz`, `co64`, and optional `udta`/`chpl` chapter markers)
//!   referencing the exact file offsets of every already-written sample, then rewrites `ftyp`
//!   (`isom` / `qt  `) at offset 0 and converts the 16-byte `free` placeholder into a 64-bit
//!   `mdat` box spanning all fragment payloads.
//! - Automatically rebases chapter timestamps relative to each segment's start timestamp,
//!   preventing split-file chapter timestamp drift.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{MediaError, MediaResult};
use crate::packet::{AudioCodec, EncoderPacket, PacketKind, VideoCodec};

/// Movie-level `mvhd` timescale (microseconds) for exact duration precision.
const MOVIE_TIMESCALE: u32 = 1_000_000;

/// Video track timescale (90 kHz MPEG clock divides 24/25/30/50/60/23.976/29.97/59.94 cleanly).
const VIDEO_TIMESCALE: u32 = 90_000;

/// Fixed byte length of the `ftyp` box (header + major + minor + 3 compatible brands).
const FTYP_BOX_SIZE: u64 = 28;

/// Fixed byte length of the `free` placeholder box, matching a 64-bit `mdat` extended header.
const FREE_PLACEHOLDER_SIZE: u64 = 16;

/// Target container flavor for [`HybridMp4Muxer`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mp4Flavor {
    /// Crash-safe fragmented MP4 during recording, soft-remuxed to standard `isom` MP4 on finalize.
    HybridMp4,
    /// Pure Fragmented MP4 (`iso6`) that remains fragmented on finalize without soft-remux.
    FragmentedMp4,
    /// Crash-safe fragmented QuickTime MOV during recording, soft-remuxed to `qt  ` MOV on finalize.
    HybridMov,
}

/// Configuration for the video track in [`HybridMp4Config`].
#[derive(Clone, Debug)]
pub struct Mp4VideoTrackConfig {
    /// Encoded video frame width in pixels.
    pub width: u32,
    /// Encoded video frame height in pixels.
    pub height: u32,
    /// Frame rate numerator (e.g., `60` or `60000`).
    pub fps_num: u32,
    /// Frame rate denominator (e.g., `1` or `1001`).
    pub fps_den: u32,
    /// Video codec used by packets on this track.
    pub codec: VideoCodec,
    /// Codec-specific configuration bytes (`avcC`, `hvcC`, `av1C`, etc.).
    pub extra_data: Vec<u8>,
}

/// Configuration for an audio track in [`HybridMp4Config`].
#[derive(Clone, Debug)]
pub struct Mp4AudioTrackConfig {
    /// Audio sample rate in Hz (e.g., `48_000`).
    pub sample_rate: u32,
    /// Number of audio channels (e.g., `2` for stereo).
    pub channels: u16,
    /// Audio codec used by packets on this track.
    pub codec: AudioCodec,
    /// Codec-specific configuration bytes (e.g., AAC `AudioSpecificConfig` or Opus `dOps`).
    pub extra_data: Vec<u8>,
}

/// Chapter marker recorded in the MP4/MOV timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChapterMarker {
    /// Human-readable chapter title.
    pub name: String,
    /// Presentation timestamp in microseconds, rebased relative to the start of this file segment.
    pub pts_usec: i64,
}

/// Configuration for creating a [`HybridMp4Muxer`].
#[derive(Clone, Debug)]
pub struct HybridMp4Config {
    /// Output container flavor (`HybridMp4`, `FragmentedMp4`, or `HybridMov`).
    pub flavor: Mp4Flavor,
    /// Optional video track configuration.
    pub video: Option<Mp4VideoTrackConfig>,
    /// Zero or more audio track configurations indexed by `EncoderPacket::track_idx`.
    pub audio_tracks: Vec<Mp4AudioTrackConfig>,
    /// Creation timestamp in seconds since the Mac/ISO epoch (1904-01-01 00:00:00 UTC).
    pub creation_time_mac_secs: u64,
    /// Optional maximum file size in bytes before [`HybridMp4Muxer::should_split`] triggers on a keyframe.
    pub split_max_bytes: Option<u64>,
    /// Optional maximum segment duration in seconds before [`HybridMp4Muxer::should_split`] triggers on a keyframe.
    pub split_max_duration_secs: Option<u64>,
}

/// Finalization statistics returned by [`HybridMp4Muxer::finalize`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4FinalStats {
    /// Total bytes written to the output file.
    pub bytes_written: u64,
    /// Total media packets muxed into the file.
    pub packets_written: u64,
    /// Total `moof`/`mdat` fragments flushed to disk.
    pub fragments_written: u32,
    /// Total movie duration in microseconds.
    pub duration_usec: i64,
    /// Number of chapter markers embedded in the finalized container.
    pub chapters_written: usize,
    /// Whether the file underwent soft-remux finalization into a non-fragmented `moov`.
    pub soft_remuxed: bool,
}

/// Buffered sample waiting to be flushed in the current `moof`/`mdat` fragment.
struct PendingSample {
    data: Arc<[u8]>,
    cts_ticks: i32,
    duration_ticks: u32,
    keyframe: bool,
}

/// Per-sample metadata retained after fragment flush to construct the final non-fragmented `moov`.
#[derive(Copy, Clone, Debug)]
struct CommittedSample {
    size: u32,
    duration: u32,
    cts: i32,
    keyframe: bool,
}

/// Per-fragment contiguous chunk metadata for `stsc` and `co64`.
#[derive(Copy, Clone, Debug)]
struct CommittedChunk {
    file_offset: u64,
    sample_count: u32,
}

/// Distinguishes video and audio track metadata internally.
#[derive(Clone, Debug)]
enum TrackMediaConfig {
    Video(Mp4VideoTrackConfig),
    Audio(Mp4AudioTrackConfig),
}

/// Internal per-track muxing state.
struct TrackState {
    track_id: u32,
    timescale: u32,
    default_sample_duration: u32,
    media: TrackMediaConfig,
    first_dts_ticks: Option<i64>,
    last_dts_ticks: Option<i64>,
    last_delta_ticks: u32,
    cumulative_decode_time: u64,
    pending: Vec<PendingSample>,
    committed_samples: Vec<CommittedSample>,
    committed_chunks: Vec<CommittedChunk>,
}

impl TrackState {
    fn new_video(track_id: u32, cfg: Mp4VideoTrackConfig) -> Self {
        let default_dur = ((VIDEO_TIMESCALE as u64 * cfg.fps_den.max(1) as u64)
            / cfg.fps_num.max(1) as u64)
            .max(1) as u32;
        Self {
            track_id,
            timescale: VIDEO_TIMESCALE,
            default_sample_duration: default_dur,
            media: TrackMediaConfig::Video(cfg),
            first_dts_ticks: None,
            last_dts_ticks: None,
            last_delta_ticks: default_dur,
            cumulative_decode_time: 0,
            pending: Vec::new(),
            committed_samples: Vec::new(),
            committed_chunks: Vec::new(),
        }
    }

    fn new_audio(track_id: u32, cfg: Mp4AudioTrackConfig) -> Self {
        let timescale = cfg.sample_rate.max(1);
        let default_dur = match cfg.codec {
            AudioCodec::Aac => 1024,
            AudioCodec::Opus => (timescale / 50).max(1), // 20 ms default
            AudioCodec::PcmF32 | AudioCodec::PcmS16 => 1024,
        };
        Self {
            track_id,
            timescale,
            default_sample_duration: default_dur,
            media: TrackMediaConfig::Audio(cfg),
            first_dts_ticks: None,
            last_dts_ticks: None,
            last_delta_ticks: default_dur,
            cumulative_decode_time: 0,
            pending: Vec::new(),
            committed_samples: Vec::new(),
            committed_chunks: Vec::new(),
        }
    }

    fn is_video(&self) -> bool {
        matches!(self.media, TrackMediaConfig::Video(_))
    }

    fn pending_payload_bytes(&self) -> u64 {
        self.pending.iter().map(|s| s.data.len() as u64).sum()
    }

    fn total_duration_ticks(&self) -> u64 {
        self.committed_samples
            .iter()
            .map(|s| s.duration as u64)
            .sum()
    }

    fn total_duration_usec(&self) -> u64 {
        let ticks = self.total_duration_ticks();
        ((ticks as u128 * MOVIE_TIMESCALE as u128) / self.timescale.max(1) as u128) as u64
    }

    fn scale_timestamp(&self, val: i64, tb_num: u32, tb_den: u32) -> i64 {
        if tb_den == 0 {
            return val;
        }
        ((val as i128 * self.timescale as i128 * tb_num.max(1) as i128) / tb_den as i128) as i64
    }

    fn push_packet(&mut self, pkt: &EncoderPacket) {
        let raw_dts = self.scale_timestamp(pkt.dts, pkt.timebase_num, pkt.timebase_den);
        let raw_pts = self.scale_timestamp(pkt.pts, pkt.timebase_num, pkt.timebase_den);

        let base_dts = *self.first_dts_ticks.get_or_insert(raw_dts);
        let dts_ticks = raw_dts.saturating_sub(base_dts);
        let pts_ticks = raw_pts.saturating_sub(base_dts);
        let cts_ticks = pts_ticks
            .saturating_sub(dts_ticks)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;

        if let Some(prev_dts) = self.last_dts_ticks {
            let delta = dts_ticks.saturating_sub(prev_dts);
            if delta > 0 && delta <= u32::MAX as i64 {
                let delta_u32 = delta as u32;
                self.last_delta_ticks = delta_u32;
                if let Some(prev_pending) = self.pending.last_mut() {
                    prev_pending.duration_ticks = delta_u32;
                } else if let Some(prev_committed) = self.committed_samples.last_mut() {
                    prev_committed.duration = delta_u32;
                }
            }
        }
        self.last_dts_ticks = Some(dts_ticks);

        let is_keyframe = if self.is_video() { pkt.keyframe } else { true };
        let is_avc_or_hevc = matches!(
            self.media,
            TrackMediaConfig::Video(ref v)
                if matches!(v.codec, VideoCodec::H264 | VideoCodec::Hevc)
        );
        let sample_data = if is_avc_or_hevc {
            if let Some(converted) = crate::packet::ensure_avcc(&pkt.data) {
                Arc::from(converted)
            } else {
                Arc::clone(&pkt.data)
            }
        } else {
            Arc::clone(&pkt.data)
        };
        self.pending.push(PendingSample {
            data: sample_data,
            cts_ticks,
            duration_ticks: self.last_delta_ticks,
            keyframe: is_keyframe,
        });
    }
}

/// Clean-room Hybrid Fragmented MP4 / MOV muxer.
///
/// Writes crash-safe fragmented `moof`/`mdat` pairs during recording and performs an in-place
/// soft-remux to a standard non-fragmented MP4/MOV on [`HybridMp4Muxer::finalize`] (unless
/// [`Mp4Flavor::FragmentedMp4`] is configured).
pub struct HybridMp4Muxer {
    writer: BufWriter<File>,
    config: HybridMp4Config,
    video_track_idx: Option<usize>,
    audio_track_indices: Vec<usize>,
    tracks: Vec<TrackState>,
    free_box_offset: u64,
    bytes_written: u64,
    packets_written: u64,
    fragments_written: u32,
    segment_start_usec: Option<i64>,
    chapters: Vec<ChapterMarker>,
    unrebased_chapters: usize,
    audio_only_pending_start_usec: Option<i64>,
}

impl HybridMp4Muxer {
    /// Creates a new [`HybridMp4Muxer`] writing to `path` with the given `config`.
    ///
    /// Immediately writes the initial `ftyp` box (`iso6` or `qt  `), a 16-byte `free`
    /// placeholder for soft-remux finalization, and the initial fragmented `moov` box
    /// (containing `mvhd`, `mvex`/`trex`, and track descriptors), then flushes to disk.
    pub fn create(path: &Path, config: HybridMp4Config) -> MediaResult<Self> {
        validate_config(&config)?;

        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);

        let mut tracks = Vec::new();
        let mut next_track_id = 1u32;
        let video_track_idx = if let Some(ref vcfg) = config.video {
            let idx = tracks.len();
            tracks.push(TrackState::new_video(next_track_id, vcfg.clone()));
            next_track_id += 1;
            Some(idx)
        } else {
            None
        };

        let mut audio_track_indices = Vec::with_capacity(config.audio_tracks.len());
        for acfg in &config.audio_tracks {
            let idx = tracks.len();
            tracks.push(TrackState::new_audio(next_track_id, acfg.clone()));
            next_track_id += 1;
            audio_track_indices.push(idx);
        }

        // 1. Write initial fragmented ftyp box (always 28 bytes).
        let ftyp = build_ftyp_box(config.flavor, false);
        debug_assert_eq!(ftyp.len() as u64, FTYP_BOX_SIZE);
        writer.write_all(&ftyp)?;

        // 2. Write 16-byte `free` placeholder (will become 64-bit `mdat` header on soft-remux).
        let free_box_offset = ftyp.len() as u64;
        let mut free_box = [0u8; FREE_PLACEHOLDER_SIZE as usize];
        free_box[0..4].copy_from_slice(&(FREE_PLACEHOLDER_SIZE as u32).to_be_bytes());
        free_box[4..8].copy_from_slice(b"free");
        writer.write_all(&free_box)?;

        // 3. Write initial fragmented `moov` box (with `mvex`/`trex` and empty sample tables).
        let init_moov = build_moov_box(&tracks, config.creation_time_mac_secs, true, &[]);
        writer.write_all(&init_moov)?;
        writer.flush()?;

        let bytes_written = free_box_offset + FREE_PLACEHOLDER_SIZE + init_moov.len() as u64;

        Ok(Self {
            writer,
            config,
            video_track_idx,
            audio_track_indices,
            tracks,
            free_box_offset,
            bytes_written,
            packets_written: 0,
            fragments_written: 0,
            segment_start_usec: None,
            chapters: Vec::new(),
            unrebased_chapters: 0,
            audio_only_pending_start_usec: None,
        })
    }

    /// Records a chapter marker at `pts_usec` (in session microseconds).
    ///
    /// Timestamps are automatically rebased relative to this segment's start timestamp so
    /// GOP-aligned split files always start chapter markers at `0` for each new file.
    pub fn add_chapter(&mut self, name: impl Into<String>, pts_usec: i64) {
        let name = name.into();
        if let Some(base) = self.segment_start_usec {
            let rebased = pts_usec.saturating_sub(base).max(0);
            self.chapters.push(ChapterMarker {
                name,
                pts_usec: rebased,
            });
        } else {
            self.chapters.push(ChapterMarker { name, pts_usec });
            self.unrebased_chapters += 1;
        }
    }

    /// Returns true if the muxer should split into a new segment file before writing `next_pkt`.
    ///
    /// Splitting is strictly GOP-aligned: this only returns `true` when `next_pkt` is a video
    /// keyframe, at least one packet has already been written, and either `split_max_bytes` or
    /// `split_max_duration_secs` has been reached or exceeded.
    pub fn should_split(&self, next_pkt: &EncoderPacket) -> bool {
        if self.packets_written == 0 {
            return false;
        }
        if next_pkt.kind != PacketKind::Video || !next_pkt.keyframe {
            return false;
        }

        if let Some(max_bytes) = self.config.split_max_bytes {
            let pending_bytes: u64 = self.tracks.iter().map(|t| t.pending_payload_bytes()).sum();
            if self.bytes_written.saturating_add(pending_bytes) >= max_bytes {
                return true;
            }
        }

        if let Some(max_secs) = self.config.split_max_duration_secs
            && let Some(start_usec) = self.segment_start_usec
        {
            let elapsed_usec = next_pkt.dts_usec.saturating_sub(start_usec);
            let max_usec = (max_secs as i64).saturating_mul(1_000_000);
            if elapsed_usec >= max_usec {
                return true;
            }
        }

        false
    }

    /// Submits an encoded video or audio packet to the muxer.
    ///
    /// On every incoming video keyframe (once the current fragment already contains samples),
    /// flushes the current fragment (`moof` + `mdat`) directly to disk for crash safety before
    /// starting the new fragment with the incoming keyframe.
    pub fn write_packet(&mut self, pkt: &EncoderPacket) -> MediaResult<()> {
        let track_array_idx = match pkt.kind {
            PacketKind::Video => self.video_track_idx.ok_or_else(|| {
                MediaError::InvalidPacket("received video packet with no video track configured".into())
            })?,
            PacketKind::Audio => *self
                .audio_track_indices
                .get(pkt.track_idx)
                .ok_or_else(|| {
                    MediaError::InvalidPacket(format!(
                        "audio track index {} out of range ({} configured)",
                        pkt.track_idx,
                        self.audio_track_indices.len()
                    ))
                })?,
        };

        // Establish segment start timestamp on first packet and rebase any pre-queued chapters.
        if self.segment_start_usec.is_none() {
            let base = if pkt.kind == PacketKind::Video {
                pkt.pts_usec()
            } else {
                pkt.dts_usec
            };
            self.segment_start_usec = Some(base);
            if self.unrebased_chapters > 0 {
                for ch in &mut self.chapters {
                    ch.pts_usec = ch.pts_usec.saturating_sub(base).max(0);
                }
                self.unrebased_chapters = 0;
            }
        }

        // Flush previous fragment cleanly on incoming video keyframe.
        if pkt.kind == PacketKind::Video && pkt.keyframe && self.has_pending_samples() {
            self.flush_fragment()?;
        }

        // Audio-only periodic fragment flush (~1 second intervals) for crash safety.
        if self.video_track_idx.is_none() {
            let start = *self
                .audio_only_pending_start_usec
                .get_or_insert(pkt.dts_usec);
            if pkt.dts_usec.saturating_sub(start) >= 1_000_000 && self.has_pending_samples() {
                self.flush_fragment()?;
                self.audio_only_pending_start_usec = Some(pkt.dts_usec);
            }
        }

        self.tracks[track_array_idx].push_packet(pkt);
        self.packets_written += 1;

        Ok(())
    }

    /// Flushes the final fragment and completes container finalization.
    ///
    /// - For [`Mp4Flavor::FragmentedMp4`], leaves the file in valid fragmented `iso6` state.
    /// - For [`Mp4Flavor::HybridMp4`] and [`Mp4Flavor::HybridMov`], performs OBS-style
    ///   **soft-remux**: appends a complete non-fragmented `moov` box referencing every sample's
    ///   exact file offset via `co64`, rewrites `ftyp` at offset `0`, and replaces the 16-byte
    ///   `free` box with a 64-bit `mdat` header covering the entire payload.
    pub fn finalize(mut self) -> MediaResult<Mp4FinalStats> {
        if self.has_pending_samples() {
            self.flush_fragment()?;
        }

        let duration_usec = self.compute_movie_duration_usec() as i64;
        let soft_remuxed = self.config.flavor != Mp4Flavor::FragmentedMp4;

        if soft_remuxed {
            // Current end of fragment payload before appending the finalized non-fragmented `moov`.
            let payload_end_offset = self.bytes_written;

            // Append complete non-fragmented `moov` with full stts/ctts/stss/stsc/stsz/co64 tables.
            let final_moov = build_moov_box(
                &self.tracks,
                self.config.creation_time_mac_secs,
                false,
                &self.chapters,
            );
            self.writer.write_all(&final_moov)?;
            self.bytes_written += final_moov.len() as u64;

            // Seek back to offset 0 and rewrite `ftyp` to finalized `isom` / `qt  ` brand.
            self.writer.seek(SeekFrom::Start(0))?;
            let final_ftyp = build_ftyp_box(self.config.flavor, true);
            debug_assert_eq!(final_ftyp.len() as u64, FTYP_BOX_SIZE);
            self.writer.write_all(&final_ftyp)?;

            // Overwrite 16-byte `free` placeholder with 64-bit `mdat` spanning `[free_box_offset..payload_end_offset)`.
            self.writer.seek(SeekFrom::Start(self.free_box_offset))?;
            let mdat_largesize = payload_end_offset
                .checked_sub(self.free_box_offset)
                .ok_or_else(|| {
                    MediaError::Muxer("invalid payload offset during soft-remux".into())
                })?;
            let mut mdat_hdr = [0u8; 16];
            mdat_hdr[0..4].copy_from_slice(&1u32.to_be_bytes());
            mdat_hdr[4..8].copy_from_slice(b"mdat");
            mdat_hdr[8..16].copy_from_slice(&mdat_largesize.to_be_bytes());
            self.writer.write_all(&mdat_hdr)?;

            // Seek back to EOF and flush.
            self.writer.seek(SeekFrom::End(0))?;
        }

        self.writer.flush()?;

        Ok(Mp4FinalStats {
            bytes_written: self.bytes_written,
            packets_written: self.packets_written,
            fragments_written: self.fragments_written,
            duration_usec,
            chapters_written: if soft_remuxed {
                self.chapters.len()
            } else {
                0
            },
            soft_remuxed,
        })
    }

    /// Returns the total number of bytes written to the underlying file so far.
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Returns the number of crash-safe `moof`/`mdat` fragments flushed to disk so far.
    pub fn fragments_written(&self) -> u32 {
        self.fragments_written
    }

    /// Returns the slice of rebased chapter markers recorded in this segment.
    pub fn chapters(&self) -> &[ChapterMarker] {
        &self.chapters
    }

    /// Returns `true` if any track currently holds buffered samples for the active fragment.
    fn has_pending_samples(&self) -> bool {
        self.tracks.iter().any(|t| !t.pending.is_empty())
    }

    /// Computes total movie duration in microseconds across all tracks.
    fn compute_movie_duration_usec(&self) -> u64 {
        self.tracks
            .iter()
            .map(TrackState::total_duration_usec)
            .max()
            .unwrap_or(0)
    }

    /// Flushes all pending samples across tracks into a single crash-safe `moof` + `mdat` pair.
    fn flush_fragment(&mut self) -> MediaResult<()> {
        if !self.has_pending_samples() {
            return Ok(());
        }

        let moof_start_offset = self.bytes_written;
        let seq_num = self.fragments_written + 1;

        // Calculate each active track's contiguous byte offset relative to start of `mdat` payload.
        let mut active_tracks: Vec<(usize, u64)> = Vec::new();
        let mut total_mdat_payload: u64 = 0;
        for (idx, track) in self.tracks.iter().enumerate() {
            if !track.pending.is_empty() {
                active_tracks.push((idx, total_mdat_payload));
                total_mdat_payload += track.pending_payload_bytes();
            }
        }

        // Build `moof` box with placeholder `trun.data_offset` values, recording patch positions.
        let mut moof_buf = Vec::new();
        let mut data_offset_patch_positions: Vec<(usize, u64)> = Vec::new();

        write_box(&mut moof_buf, b"moof", |moof_payload| {
            // `mfhd` (Movie Fragment Header)
            write_full_box(moof_payload, b"mfhd", 0, 0, |p| {
                p.extend_from_slice(&seq_num.to_be_bytes());
            });

            // Per-track `traf`
            for &(track_idx, _) in &active_tracks {
                let track = &self.tracks[track_idx];
                write_box(moof_payload, b"traf", |traf_payload| {
                    // `tfhd`: flags = 0x020000 (default-base-is-moof)
                    write_full_box(traf_payload, b"tfhd", 0, 0x02_0000, |p| {
                        p.extend_from_slice(&track.track_id.to_be_bytes());
                    });

                    // `tfdt` v1: 64-bit baseMediaDecodeTime
                    write_full_box(traf_payload, b"tfdt", 1, 0, |p| {
                        p.extend_from_slice(&track.cumulative_decode_time.to_be_bytes());
                    });

                    // `trun` v1 (supports signed i32 composition time offsets for negative CTS!)
                    // flags: data-offset (0x01) | duration (0x100) | size (0x200) | flags (0x400) | cts (0x800)
                    let trun_flags: u32 = 0x00_0F01;
                    let sample_count = track.pending.len() as u32;
                    let is_video = track.is_video();

                    write_full_box(traf_payload, b"trun", 1, trun_flags, |p| {
                        p.extend_from_slice(&sample_count.to_be_bytes());
                        p.extend_from_slice(&0i32.to_be_bytes()); // patched once `moof` size is finalized

                        for sample in &track.pending {
                            p.extend_from_slice(&sample.duration_ticks.to_be_bytes());
                            p.extend_from_slice(&(sample.data.len() as u32).to_be_bytes());
                            let sample_flags: u32 = if !is_video || sample.keyframe {
                                0x0200_0000 // depends_on=2 (does not depend), is_non_sync=0
                            } else {
                                0x0101_0000 // depends_on=1 (depends), is_non_sync=1
                            };
                            p.extend_from_slice(&sample_flags.to_be_bytes());
                            p.extend_from_slice(&sample.cts_ticks.to_be_bytes());
                        }
                    });
                });
            }
        });

        // Locate each `trun` inside `moof_buf` and patch its `data_offset` field accurately.
        let moof_size = moof_buf.len() as u64;
        let mdat_header_size: u64 = if total_mdat_payload + 8 > u32::MAX as u64 {
            16
        } else {
            8
        };

        locate_trun_data_offsets(&moof_buf, &mut data_offset_patch_positions, &active_tracks);
        if data_offset_patch_positions.len() != active_tracks.len() {
            return Err(MediaError::Muxer(
                "internal error patching trun data_offset fields".into(),
            ));
        }

        for &(patch_pos, mdat_rel_offset) in &data_offset_patch_positions {
            let rel_from_moof = moof_size + mdat_header_size + mdat_rel_offset;
            let data_offset_i32 = i32::try_from(rel_from_moof).map_err(|_| {
                MediaError::Muxer("fragment moof+mdat offset exceeds i32 range".into())
            })?;
            moof_buf[patch_pos..patch_pos + 4].copy_from_slice(&data_offset_i32.to_be_bytes());
        }

        // Write `moof`
        self.writer.write_all(&moof_buf)?;

        // Write `mdat` header (32-bit or 64-bit if fragment payload > 4 GiB)
        if mdat_header_size == 8 {
            let mdat_size = (8 + total_mdat_payload) as u32;
            self.writer.write_all(&mdat_size.to_be_bytes())?;
            self.writer.write_all(b"mdat")?;
        } else {
            let mdat_largesize = 16 + total_mdat_payload;
            self.writer.write_all(&1u32.to_be_bytes())?;
            self.writer.write_all(b"mdat")?;
            self.writer.write_all(&mdat_largesize.to_be_bytes())?;
        }

        // Write contiguous payloads for each active track and record committed chunks/samples.
        let mdat_payload_file_offset = moof_start_offset + moof_size + mdat_header_size;
        for &(track_idx, mdat_rel_offset) in &active_tracks {
            let track = &mut self.tracks[track_idx];
            let chunk_file_offset = mdat_payload_file_offset + mdat_rel_offset;
            let sample_count = track.pending.len() as u32;

            for sample in track.pending.drain(..) {
                self.writer.write_all(&sample.data)?;
                track.cumulative_decode_time = track
                    .cumulative_decode_time
                    .saturating_add(sample.duration_ticks as u64);
                track.committed_samples.push(CommittedSample {
                    size: sample.data.len() as u32,
                    duration: sample.duration_ticks,
                    cts: sample.cts_ticks,
                    keyframe: sample.keyframe,
                });
            }

            track.committed_chunks.push(CommittedChunk {
                file_offset: chunk_file_offset,
                sample_count,
            });
        }

        // Flush to OS/disk immediately for crash safety!
        self.writer.flush()?;

        self.bytes_written = mdat_payload_file_offset + total_mdat_payload;
        self.fragments_written += 1;

        Ok(())
    }
}

/// Validates [`HybridMp4Config`] parameters before creating the output file.
fn validate_config(cfg: &HybridMp4Config) -> MediaResult<()> {
    if cfg.video.is_none() && cfg.audio_tracks.is_empty() {
        return Err(MediaError::InvalidConfig(
            "MP4 muxer requires at least one video or audio track".into(),
        ));
    }
    if let Some(ref v) = cfg.video {
        if v.width == 0 || v.height == 0 {
            return Err(MediaError::InvalidConfig(
                "video width and height must be non-zero".into(),
            ));
        }
        if v.fps_num == 0 || v.fps_den == 0 {
            return Err(MediaError::InvalidConfig(
                "video fps_num and fps_den must be non-zero".into(),
            ));
        }
    }
    for (i, a) in cfg.audio_tracks.iter().enumerate() {
        if a.sample_rate == 0 || a.channels == 0 {
            return Err(MediaError::InvalidConfig(format!(
                "audio track {i} sample_rate and channels must be non-zero"
            )));
        }
    }
    Ok(())
}

/// Walks a serialized `moof` box to locate the exact byte offset of every `trun.data_offset` field.
fn locate_trun_data_offsets(
    moof_buf: &[u8],
    out: &mut Vec<(usize, u64)>,
    active_tracks: &[(usize, u64)],
) {
    let mut active_cursor = 0usize;
    let mut pos = 8usize; // skip `moof` 8-byte header
    while pos + 8 <= moof_buf.len() {
        let box_size = u32::from_be_bytes(moof_buf[pos..pos + 4].try_into().unwrap()) as usize;
        if box_size < 8 || pos + box_size > moof_buf.len() {
            break;
        }
        let fourcc = &moof_buf[pos + 4..pos + 8];
        if fourcc == b"traf" {
            let traf_end = pos + box_size;
            let mut inner = pos + 8;
            while inner + 8 <= traf_end {
                let inner_size =
                    u32::from_be_bytes(moof_buf[inner..inner + 4].try_into().unwrap()) as usize;
                if inner_size < 8 || inner + inner_size > traf_end {
                    break;
                }
                if &moof_buf[inner + 4..inner + 8] == b"trun" {
                    // `trun`: 8-byte box hdr + 4-byte ver/flags + 4-byte sample_count = +16 is `data_offset`
                    let data_offset_pos = inner + 16;
                    if active_cursor < active_tracks.len() && data_offset_pos + 4 <= traf_end {
                        out.push((data_offset_pos, active_tracks[active_cursor].1));
                        active_cursor += 1;
                    }
                }
                inner += inner_size;
            }
        }
        pos += box_size;
    }
}

/// Builds the 28-byte `ftyp` box for initial fragmented state or finalized soft-remux state.
fn build_ftyp_box(flavor: Mp4Flavor, finalized: bool) -> Vec<u8> {
    let (major, compat): (&[u8; 4], [&[u8; 4]; 3]) = match (flavor, finalized) {
        (Mp4Flavor::HybridMp4, false) | (Mp4Flavor::FragmentedMp4, _) => {
            (b"iso6", [b"isom", b"iso6", b"mp41"])
        }
        (Mp4Flavor::HybridMp4, true) => (b"isom", [b"isom", b"iso2", b"mp41"]),
        (Mp4Flavor::HybridMov, false) => (b"qt  ", [b"qt  ", b"iso6", b"mp41"]),
        (Mp4Flavor::HybridMov, true) => (b"qt  ", [b"qt  ", b"isom", b"mp41"]),
    };

    let mut buf = Vec::with_capacity(FTYP_BOX_SIZE as usize);
    write_box(&mut buf, b"ftyp", |p| {
        p.extend_from_slice(major);
        p.extend_from_slice(&0x0000_0200u32.to_be_bytes()); // minor version 512
        for brand in compat {
            p.extend_from_slice(brand);
        }
    });
    buf
}

/// Builds either the initial fragmented `moov` (with `mvex`/`trex`) or final non-fragmented `moov`.
fn build_moov_box(
    tracks: &[TrackState],
    creation_time: u64,
    fragmented: bool,
    chapters: &[ChapterMarker],
) -> Vec<u8> {
    let movie_duration_usec: u64 = if fragmented {
        0
    } else {
        tracks
            .iter()
            .map(TrackState::total_duration_usec)
            .max()
            .unwrap_or(0)
    };
    let next_track_id = (tracks.len() as u32) + 1;

    let mut buf = Vec::new();
    write_box(&mut buf, b"moov", |moov| {
        // `mvhd` v1 (64-bit timestamps and duration)
        write_full_box(moov, b"mvhd", 1, 0, |p| {
            p.extend_from_slice(&creation_time.to_be_bytes());
            p.extend_from_slice(&creation_time.to_be_bytes());
            p.extend_from_slice(&MOVIE_TIMESCALE.to_be_bytes());
            p.extend_from_slice(&movie_duration_usec.to_be_bytes());
            p.extend_from_slice(&0x0001_0000i32.to_be_bytes()); // rate = 1.0
            p.extend_from_slice(&0x0100i16.to_be_bytes()); // volume = 1.0
            p.extend_from_slice(&[0u8; 10]); // reserved
            write_identity_matrix(p);
            p.extend_from_slice(&[0u8; 24]); // pre_defined
            p.extend_from_slice(&next_track_id.to_be_bytes());
        });

        // `mvex` (Movie Extends) for initial fragmented `moov`
        if fragmented {
            write_box(moov, b"mvex", |mvex| {
                for track in tracks {
                    write_full_box(mvex, b"trex", 0, 0, |p| {
                        p.extend_from_slice(&track.track_id.to_be_bytes());
                        p.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
                        p.extend_from_slice(&track.default_sample_duration.to_be_bytes());
                        p.extend_from_slice(&0u32.to_be_bytes()); // default_sample_size
                        p.extend_from_slice(&0u32.to_be_bytes()); // default_sample_flags
                    });
                }
            });
        }

        // Per-track `trak` boxes
        for track in tracks {
            write_trak_box(moov, track, creation_time, fragmented);
        }

        // Optional `udta`/`chpl` Nero-style chapter list box for finalized container
        if !fragmented && !chapters.is_empty() {
            write_box(moov, b"udta", |udta| {
                write_full_box(udta, b"chpl", 1, 0, |p| {
                    p.extend_from_slice(&0u32.to_be_bytes()); // reserved
                    let count = chapters.len().min(255) as u8;
                    p.push(count);
                    for ch in chapters.iter().take(count as usize) {
                        // Nero `chpl` timestamps are in 100-nanosecond units (10 * usec).
                        let ts_100ns = (ch.pts_usec.max(0) as u64).saturating_mul(10);
                        p.extend_from_slice(&ts_100ns.to_be_bytes());
                        let name_bytes = ch.name.as_bytes();
                        let len = name_bytes.len().min(255) as u8;
                        p.push(len);
                        p.extend_from_slice(&name_bytes[..len as usize]);
                    }
                });
            });
        }
    });
    buf
}

/// Serializes a single `trak` box (`tkhd` + `mdia`).
fn write_trak_box(out: &mut Vec<u8>, track: &TrackState, creation_time: u64, fragmented: bool) {
    let track_duration_movie = if fragmented {
        0
    } else {
        track.total_duration_usec()
    };
    let track_duration_media = if fragmented {
        0
    } else {
        track.total_duration_ticks()
    };

    let (width_16_16, height_16_16, volume_8_8, handler_type, handler_name) = match &track.media {
        TrackMediaConfig::Video(v) => (
            v.width << 16,
            v.height << 16,
            0i16,
            b"vide",
            b"ROBS VideoHandler\0".as_slice(),
        ),
        TrackMediaConfig::Audio(_) => (
            0u32,
            0u32,
            0x0100i16,
            b"soun",
            b"ROBS SoundHandler\0".as_slice(),
        ),
    };

    write_box(out, b"trak", |trak| {
        // `tkhd` v1 (flags = 0x03: track_enabled | track_in_movie)
        write_full_box(trak, b"tkhd", 1, 0x00_0003, |p| {
            p.extend_from_slice(&creation_time.to_be_bytes());
            p.extend_from_slice(&creation_time.to_be_bytes());
            p.extend_from_slice(&track.track_id.to_be_bytes());
            p.extend_from_slice(&0u32.to_be_bytes()); // reserved
            p.extend_from_slice(&track_duration_movie.to_be_bytes());
            p.extend_from_slice(&[0u8; 8]); // reserved
            p.extend_from_slice(&0i16.to_be_bytes()); // layer
            p.extend_from_slice(&0i16.to_be_bytes()); // alternate_group
            p.extend_from_slice(&volume_8_8.to_be_bytes());
            p.extend_from_slice(&0u16.to_be_bytes()); // reserved
            write_identity_matrix(p);
            p.extend_from_slice(&width_16_16.to_be_bytes());
            p.extend_from_slice(&height_16_16.to_be_bytes());
        });

        // `mdia`
        write_box(trak, b"mdia", |mdia| {
            // `mdhd` v1
            write_full_box(mdia, b"mdhd", 1, 0, |p| {
                p.extend_from_slice(&creation_time.to_be_bytes());
                p.extend_from_slice(&creation_time.to_be_bytes());
                p.extend_from_slice(&track.timescale.to_be_bytes());
                p.extend_from_slice(&track_duration_media.to_be_bytes());
                p.extend_from_slice(&0x55C4u16.to_be_bytes()); // ISO-639-2 "und"
                p.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
            });

            // `hdlr`
            write_full_box(mdia, b"hdlr", 0, 0, |p| {
                p.extend_from_slice(&0u32.to_be_bytes()); // pre_defined
                p.extend_from_slice(handler_type);
                p.extend_from_slice(&[0u8; 12]); // reserved
                p.extend_from_slice(handler_name);
            });

            // `minf`
            write_box(mdia, b"minf", |minf| {
                if track.is_video() {
                    write_full_box(minf, b"vmhd", 0, 1, |p| {
                        p.extend_from_slice(&[0u8; 8]); // graphicsmode + opcolor[3]
                    });
                } else {
                    write_full_box(minf, b"smhd", 0, 0, |p| {
                        p.extend_from_slice(&[0u8; 4]); // balance + reserved
                    });
                }

                // `dinf` -> `dref` -> `url ` (self-contained flag = 1)
                write_box(minf, b"dinf", |dinf| {
                    write_full_box(dinf, b"dref", 0, 0, |dref| {
                        dref.extend_from_slice(&1u32.to_be_bytes());
                        write_full_box(dref, b"url ", 0, 1, |_| {});
                    });
                });

                // `stbl`
                write_stbl_box(minf, track, fragmented);
            });
        });
    });
}

/// Serializes the Sample Table Box (`stbl`) containing `stsd`, `stts`, optional `ctts`/`stss`,
/// `stsc`, `stsz`, and `co64` (or empty `stco` for fragmented initial `moov`).
fn write_stbl_box(out: &mut Vec<u8>, track: &TrackState, fragmented: bool) {
    write_box(out, b"stbl", |stbl| {
        // `stsd` (Sample Description)
        write_full_box(stbl, b"stsd", 0, 0, |stsd| {
            stsd.extend_from_slice(&1u32.to_be_bytes()); // entry_count = 1
            match &track.media {
                TrackMediaConfig::Video(v) => write_video_sample_entry(stsd, v),
                TrackMediaConfig::Audio(a) => write_audio_sample_entry(stsd, a),
            }
        });

        if fragmented {
            // Fragmented `moov` uses empty mandatory sample tables.
            write_full_box(stbl, b"stts", 0, 0, |p| {
                p.extend_from_slice(&0u32.to_be_bytes());
            });
            write_full_box(stbl, b"stsc", 0, 0, |p| {
                p.extend_from_slice(&0u32.to_be_bytes());
            });
            write_full_box(stbl, b"stsz", 0, 0, |p| {
                p.extend_from_slice(&0u32.to_be_bytes()); // sample_size
                p.extend_from_slice(&0u32.to_be_bytes()); // sample_count
            });
            write_full_box(stbl, b"stco", 0, 0, |p| {
                p.extend_from_slice(&0u32.to_be_bytes());
            });
            return;
        }

        let samples = &track.committed_samples;

        // `stts` (Decoding Time-to-Sample, run-length encoded)
        let mut stts_entries: Vec<(u32, u32)> = Vec::new();
        for s in samples {
            if let Some(last) = stts_entries.last_mut()
                && last.1 == s.duration
            {
                last.0 += 1;
            } else {
                stts_entries.push((1, s.duration));
            }
        }
        write_full_box(stbl, b"stts", 0, 0, |p| {
            p.extend_from_slice(&(stts_entries.len() as u32).to_be_bytes());
            for (count, delta) in &stts_entries {
                p.extend_from_slice(&count.to_be_bytes());
                p.extend_from_slice(&delta.to_be_bytes());
            }
        });

        // `ctts` v1 (Composition Time-to-Sample, signed i32 for negative CTS support)
        if samples.iter().any(|s| s.cts != 0) {
            let mut ctts_entries: Vec<(u32, i32)> = Vec::new();
            for s in samples {
                if let Some(last) = ctts_entries.last_mut()
                    && last.1 == s.cts
                {
                    last.0 += 1;
                } else {
                    ctts_entries.push((1, s.cts));
                }
            }
            write_full_box(stbl, b"ctts", 1, 0, |p| {
                p.extend_from_slice(&(ctts_entries.len() as u32).to_be_bytes());
                for (count, offset) in &ctts_entries {
                    p.extend_from_slice(&count.to_be_bytes());
                    p.extend_from_slice(&offset.to_be_bytes());
                }
            });
        }

        // `stss` (Sync Sample Table for video keyframes, 1-based sample numbers)
        if track.is_video() {
            let sync_samples: Vec<u32> = samples
                .iter()
                .enumerate()
                .filter(|(_, s)| s.keyframe)
                .map(|(i, _)| (i as u32) + 1)
                .collect();
            write_full_box(stbl, b"stss", 0, 0, |p| {
                p.extend_from_slice(&(sync_samples.len() as u32).to_be_bytes());
                for sample_num in &sync_samples {
                    p.extend_from_slice(&sample_num.to_be_bytes());
                }
            });
        }

        // `stsc` (Sample-to-Chunk, run-length encoded across contiguous fragment chunks)
        let mut stsc_entries: Vec<(u32, u32, u32)> = Vec::new();
        for (idx, chunk) in track.committed_chunks.iter().enumerate() {
            let first_chunk = (idx as u32) + 1;
            if let Some(last) = stsc_entries.last()
                && last.1 == chunk.sample_count
            {
                continue;
            }
            stsc_entries.push((first_chunk, chunk.sample_count, 1));
        }
        write_full_box(stbl, b"stsc", 0, 0, |p| {
            p.extend_from_slice(&(stsc_entries.len() as u32).to_be_bytes());
            for (first_chunk, samples_per_chunk, desc_idx) in &stsc_entries {
                p.extend_from_slice(&first_chunk.to_be_bytes());
                p.extend_from_slice(&samples_per_chunk.to_be_bytes());
                p.extend_from_slice(&desc_idx.to_be_bytes());
            }
        });

        // `stsz` (Sample Sizes)
        write_full_box(stbl, b"stsz", 0, 0, |p| {
            p.extend_from_slice(&0u32.to_be_bytes()); // variable sample_size
            p.extend_from_slice(&(samples.len() as u32).to_be_bytes());
            for s in samples {
                p.extend_from_slice(&s.size.to_be_bytes());
            }
        });

        // `co64` (64-bit Chunk Offsets pointing directly into the written fragment `mdat` bytes)
        write_full_box(stbl, b"co64", 0, 0, |p| {
            p.extend_from_slice(&(track.committed_chunks.len() as u32).to_be_bytes());
            for chunk in &track.committed_chunks {
                p.extend_from_slice(&chunk.file_offset.to_be_bytes());
            }
        });
    });
}

/// Writes an ISO/IEC 14496-12 VisualSampleEntry (`avc1`, `hvc1`, `av01`, `mjpa`, `mp4v`).
fn write_video_sample_entry(out: &mut Vec<u8>, v: &Mp4VideoTrackConfig) {
    let fourcc: &[u8; 4] = match v.codec {
        VideoCodec::H264 => b"avc1",
        VideoCodec::Hevc => b"hvc1",
        VideoCodec::Av1 => b"av01",
        VideoCodec::Mjpeg => b"mjpa",
        VideoCodec::RawRgba => b"mp4v",
    };

    write_box(out, fourcc, |p| {
        p.extend_from_slice(&[0u8; 6]); // reserved
        p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
        p.extend_from_slice(&[0u8; 16]); // pre_defined + reserved + pre_defined[3]
        p.extend_from_slice(&(v.width as u16).to_be_bytes());
        p.extend_from_slice(&(v.height as u16).to_be_bytes());
        p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution = 72 dpi
        p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution = 72 dpi
        p.extend_from_slice(&0u32.to_be_bytes()); // reserved
        p.extend_from_slice(&1u16.to_be_bytes()); // frame_count
        p.extend_from_slice(&[0u8; 32]); // compressorname
        p.extend_from_slice(&0x0018u16.to_be_bytes()); // depth = 24
        p.extend_from_slice(&(-1i16).to_be_bytes()); // pre_defined = -1

        match v.codec {
            VideoCodec::H264 => {
                write_box(p, b"avcC", |cfg| {
                    if v.extra_data.is_empty() {
                        // Minimal valid AVCDecoderConfigurationRecord (High Profile, Level 4.0)
                        cfg.extend_from_slice(&[0x01, 0x64, 0x00, 0x28, 0xFF, 0xE0, 0x00]);
                    } else {
                        cfg.extend_from_slice(&v.extra_data);
                    }
                });
            }
            VideoCodec::Hevc => {
                write_box(p, b"hvcC", |cfg| {
                    if v.extra_data.is_empty() {
                        // Minimal 23-byte HEVCDecoderConfigurationRecord
                        let mut minimal = [0u8; 23];
                        minimal[0] = 0x01; // configurationVersion
                        minimal[21] = 0xFF; // lengthSizeMinusOne = 3 (4-byte NAL lengths)
                        cfg.extend_from_slice(&minimal);
                    } else {
                        cfg.extend_from_slice(&v.extra_data);
                    }
                });
            }
            VideoCodec::Av1 => {
                write_box(p, b"av1C", |cfg| {
                    if v.extra_data.is_empty() {
                        cfg.extend_from_slice(&[0x81, 0x04, 0x0C, 0x00]);
                    } else {
                        cfg.extend_from_slice(&v.extra_data);
                    }
                });
            }
            VideoCodec::Mjpeg | VideoCodec::RawRgba => {
                if !v.extra_data.is_empty() {
                    write_box(p, b"esds", |cfg| {
                        cfg.extend_from_slice(&v.extra_data);
                    });
                }
            }
        }
    });
}

/// Writes an ISO/IEC 14496-12 AudioSampleEntry (`mp4a`, `Opus`, `sowt`, `lpcm`).
fn write_audio_sample_entry(out: &mut Vec<u8>, a: &Mp4AudioTrackConfig) {
    let fourcc: &[u8; 4] = match a.codec {
        AudioCodec::Aac => b"mp4a",
        AudioCodec::Opus => b"Opus",
        AudioCodec::PcmS16 => b"sowt",
        AudioCodec::PcmF32 => b"lpcm",
    };
    let sample_size: u16 = match a.codec {
        AudioCodec::PcmF32 => 32,
        AudioCodec::Aac | AudioCodec::Opus | AudioCodec::PcmS16 => 16,
    };

    write_box(out, fourcc, |p| {
        p.extend_from_slice(&[0u8; 6]); // reserved
        p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
        p.extend_from_slice(&[0u8; 8]); // reserved[2]
        p.extend_from_slice(&a.channels.to_be_bytes());
        p.extend_from_slice(&sample_size.to_be_bytes());
        p.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
        p.extend_from_slice(&0u16.to_be_bytes()); // reserved
        p.extend_from_slice(&(a.sample_rate << 16).to_be_bytes()); // fixed 16.16

        match a.codec {
            AudioCodec::Aac => {
                let asc = if a.extra_data.is_empty() {
                    synthesize_aac_asc(a.sample_rate, a.channels)
                } else {
                    a.extra_data.clone()
                };
                write_full_box(p, b"esds", 0, 0, |esds| {
                    write_aac_es_descriptor(esds, &asc);
                });
            }
            AudioCodec::Opus => {
                write_box(p, b"dOps", |dops| {
                    if a.extra_data.is_empty() {
                        dops.push(0); // Version
                        dops.push(a.channels.min(255) as u8);
                        dops.extend_from_slice(&312u16.to_be_bytes()); // PreSkip
                        dops.extend_from_slice(&a.sample_rate.to_be_bytes());
                        dops.extend_from_slice(&0i16.to_be_bytes()); // OutputGain
                        dops.push(0); // ChannelMappingFamily
                    } else {
                        dops.extend_from_slice(&a.extra_data);
                    }
                });
            }
            AudioCodec::PcmF32 | AudioCodec::PcmS16 => {}
        }
    });
}

/// Synthesizes a 2-byte MPEG-4 AAC-LC `AudioSpecificConfig` from sample rate and channels.
fn synthesize_aac_asc(sample_rate: u32, channels: u16) -> Vec<u8> {
    let freq_idx: u8 = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        7_350 => 12,
        _ => 3, // default 48 kHz
    };
    let object_type: u8 = 2; // AAC-LC
    let ch_cfg: u8 = (channels.min(7)) as u8;
    let b0 = (object_type << 3) | (freq_idx >> 1);
    let b1 = ((freq_idx & 1) << 7) | (ch_cfg << 3);
    vec![b0, b1]
}

/// Writes an ISO 14496-1 `ES_Descriptor` wrapping an AAC `AudioSpecificConfig`.
fn write_aac_es_descriptor(out: &mut Vec<u8>, asc: &[u8]) {
    let dec_spec_len = asc.len().min(127) as u8;
    let dec_cfg_len = 13 + 2 + dec_spec_len;
    let es_len = 3 + 2 + dec_cfg_len + 3;

    // ES_DescrTag (0x03)
    out.push(0x03);
    out.push(es_len);
    out.extend_from_slice(&0u16.to_be_bytes()); // ES_ID
    out.push(0x00); // flags

    // DecoderConfigDescrTag (0x04)
    out.push(0x04);
    out.push(dec_cfg_len);
    out.push(0x40); // objectTypeIndication: MPEG-4 Audio
    out.push(0x15); // streamType: AudioStream (5 << 2 | 1)
    out.extend_from_slice(&[0x00, 0x00, 0x00]); // bufferSizeDB
    out.extend_from_slice(&128_000u32.to_be_bytes()); // maxBitrate
    out.extend_from_slice(&128_000u32.to_be_bytes()); // avgBitrate

    // DecSpecificInfoTag (0x05)
    out.push(0x05);
    out.push(dec_spec_len);
    out.extend_from_slice(&asc[..dec_spec_len as usize]);

    // SLConfigDescrTag (0x06)
    out.extend_from_slice(&[0x06, 0x01, 0x02]);
}

/// Writes the standard 3×3 ISO BMFF identity transformation matrix (36 bytes).
fn write_identity_matrix(out: &mut Vec<u8>) {
    let matrix: [i32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    for val in matrix {
        out.extend_from_slice(&val.to_be_bytes());
    }
}

/// Writes a standard 32-bit ISO BMFF box (`size + fourcc + payload`).
fn write_box<F: FnOnce(&mut Vec<u8>)>(out: &mut Vec<u8>, fourcc: &[u8; 4], body: F) {
    let start = out.len();
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(fourcc);
    body(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// Writes an ISO BMFF FullBox (`size + fourcc + version + 24-bit flags + payload`).
fn write_full_box<F: FnOnce(&mut Vec<u8>)>(
    out: &mut Vec<u8>,
    fourcc: &[u8; 4],
    version: u8,
    flags: u32,
    body: F,
) {
    write_box(out, fourcc, |p| {
        let vf = ((version as u32) << 24) | (flags & 0x00FF_FFFF);
        p.extend_from_slice(&vf.to_be_bytes());
        body(p);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::NalPriority;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_mp4_path(label: &str) -> std::path::PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "robs_mp4_test_{}_{}_{}.mp4",
            label,
            std::process::id(),
            id
        ))
    }

    #[derive(Debug, Clone)]
    struct ParsedBox {
        fourcc: [u8; 4],
        file_offset: usize,
        header_size: usize,
        total_size: usize,
        is_extended_64: bool,
    }

    impl ParsedBox {
        fn payload<'a>(&self, data: &'a [u8]) -> &'a [u8] {
            &data[self.file_offset + self.header_size..self.file_offset + self.total_size]
        }
    }

    fn parse_boxes(data: &[u8], start: usize, end: usize) -> Vec<ParsedBox> {
        let mut boxes = Vec::new();
        let mut pos = start;
        while pos + 8 <= end {
            let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            let fourcc: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
            let (header_size, total_size, is_extended_64) = if size32 == 1 {
                assert!(pos + 16 <= end, "truncated 64-bit box header");
                let size64 = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()) as usize;
                (16, size64, true)
            } else if size32 == 0 {
                (8, end - pos, false)
            } else {
                (8, size32, false)
            };
            assert!(total_size >= header_size && pos + total_size <= end);
            boxes.push(ParsedBox {
                fourcc,
                file_offset: pos,
                header_size,
                total_size,
                is_extended_64,
            });
            pos += total_size;
        }
        assert_eq!(pos, end, "trailing unparsed bytes inside box container");
        boxes
    }

    fn find_box<'a>(boxes: &'a [ParsedBox], fourcc: &[u8; 4]) -> Option<&'a ParsedBox> {
        boxes.iter().find(|b| &b.fourcc == fourcc)
    }

    fn make_video_pkt(frame_idx: i64, pts_offset_frames: i64, keyframe: bool, payload: Vec<u8>) -> EncoderPacket {
        let dts = frame_idx;
        let pts = frame_idx + pts_offset_frames;
        let dts_usec = frame_idx * 1_000_000 / 30;
        EncoderPacket {
            data: Arc::from(payload.into_boxed_slice()),
            kind: PacketKind::Video,
            track_idx: 0,
            pts,
            dts,
            timebase_num: 1,
            timebase_den: 30,
            dts_usec,
            sys_dts_usec: dts_usec,
            keyframe,
            priority: if keyframe { NalPriority::Highest } else { NalPriority::High },
            drop_priority: if keyframe { NalPriority::Highest } else { NalPriority::Low },
        }
    }

    fn make_audio_pkt(track_idx: usize, sample_pos: i64, payload: Vec<u8>) -> EncoderPacket {
        let dts_usec = sample_pos * 1_000_000 / 48_000;
        EncoderPacket {
            data: Arc::from(payload.into_boxed_slice()),
            kind: PacketKind::Audio,
            track_idx,
            pts: sample_pos,
            dts: sample_pos,
            timebase_num: 1,
            timebase_den: 48_000,
            dts_usec,
            sys_dts_usec: dts_usec,
            keyframe: true,
            priority: NalPriority::Highest,
            drop_priority: NalPriority::Highest,
        }
    }

    fn default_hybrid_config(flavor: Mp4Flavor) -> HybridMp4Config {
        HybridMp4Config {
            flavor,
            video: Some(Mp4VideoTrackConfig {
                width: 1920,
                height: 1080,
                fps_num: 30,
                fps_den: 1,
                codec: VideoCodec::H264,
                extra_data: vec![0x01, 0x64, 0x00, 0x28, 0xFF, 0xE0, 0x00],
            }),
            audio_tracks: vec![Mp4AudioTrackConfig {
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Aac,
                extra_data: vec![0x11, 0x90],
            }],
            creation_time_mac_secs: 3_800_000_000,
            split_max_bytes: None,
            split_max_duration_secs: None,
        }
    }

    #[test]
    fn hybrid_mp4_soft_remux_box_hierarchy_and_co64_byte_accuracy() {
        let path = temp_mp4_path("hybrid_remux");
        let cfg = default_hybrid_config(Mp4Flavor::HybridMp4);
        let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();

        // 2 GOPs with B-frame negative CTS on frame 2 & 5
        let video_payloads = vec![
            b"V_GOP0_KF_PAYLOAD_0001".to_vec(),
            b"V_GOP0_P1_PAYLOAD_0002".to_vec(),
            b"V_GOP0_B2_NEG_CTS_0003".to_vec(),
            b"V_GOP1_KF_PAYLOAD_0004".to_vec(),
            b"V_GOP1_P4_PAYLOAD_0005".to_vec(),
        ];
        let audio_payloads = vec![
            b"A_FRAME_00".to_vec(),
            b"A_FRAME_01".to_vec(),
            b"A_FRAME_02".to_vec(),
        ];

        // Fragment 1 (GOP 0)
        muxer.write_packet(&make_video_pkt(0, 0, true, video_payloads[0].clone())).unwrap();
        muxer.write_packet(&make_audio_pkt(0, 0, audio_payloads[0].clone())).unwrap();
        muxer.write_packet(&make_video_pkt(1, 2, false, video_payloads[1].clone())).unwrap();
        muxer.write_packet(&make_video_pkt(2, -1, false, video_payloads[2].clone())).unwrap();
        muxer.write_packet(&make_audio_pkt(0, 1024, audio_payloads[1].clone())).unwrap();
        assert_eq!(muxer.fragments_written(), 0);

        // Fragment 2 starts on video keyframe -> flushes Fragment 1 immediately
        muxer.write_packet(&make_video_pkt(3, 0, true, video_payloads[3].clone())).unwrap();
        assert_eq!(muxer.fragments_written(), 1);
        muxer.write_packet(&make_video_pkt(4, 0, false, video_payloads[4].clone())).unwrap();
        muxer.write_packet(&make_audio_pkt(0, 2048, audio_payloads[2].clone())).unwrap();

        let stats = muxer.finalize().unwrap();
        assert!(stats.soft_remuxed);
        assert_eq!(stats.fragments_written, 2);
        assert_eq!(stats.packets_written, 8);

        let file_bytes = fs::read(&path).unwrap();
        assert_eq!(file_bytes.len() as u64, stats.bytes_written);

        // Top-level boxes must be EXACTLY: ftyp (isom), 64-bit mdat, moov
        let top = parse_boxes(&file_bytes, 0, file_bytes.len());
        assert_eq!(top.len(), 3);
        assert_eq!(&top[0].fourcc, b"ftyp");
        assert_eq!(&top[0].payload(&file_bytes)[0..4], b"isom");
        assert_eq!(&top[1].fourcc, b"mdat");
        assert!(top[1].is_extended_64, "soft-remux mdat must use 64-bit largesize");
        assert_eq!(&top[2].fourcc, b"moov");

        // Inspect `moov` children
        let moov_children = parse_boxes(
            &file_bytes,
            top[2].file_offset + top[2].header_size,
            top[2].file_offset + top[2].total_size,
        );
        let mvhd = find_box(&moov_children, b"mvhd").expect("mvhd missing");
        let mvhd_p = mvhd.payload(&file_bytes);
        assert_eq!(mvhd_p[0], 1, "mvhd must be version 1");
        let creation_time = u64::from_be_bytes(mvhd_p[4..12].try_into().unwrap());
        assert_eq!(creation_time, 3_800_000_000);

        // Must NOT contain mvex in finalized non-fragmented moov
        assert!(find_box(&moov_children, b"mvex").is_none());

        // Inspect video trak `stbl`
        let traks: Vec<&ParsedBox> = moov_children.iter().filter(|b| &b.fourcc == b"trak").collect();
        assert_eq!(traks.len(), 2);

        let v_mdia = find_box(
            &parse_boxes(&file_bytes, traks[0].file_offset + 8, traks[0].file_offset + traks[0].total_size),
            b"mdia",
        )
        .unwrap()
        .clone();
        let v_minf = find_box(
            &parse_boxes(&file_bytes, v_mdia.file_offset + 8, v_mdia.file_offset + v_mdia.total_size),
            b"minf",
        )
        .unwrap()
        .clone();
        let v_stbl = find_box(
            &parse_boxes(&file_bytes, v_minf.file_offset + 8, v_minf.file_offset + v_minf.total_size),
            b"stbl",
        )
        .unwrap()
        .clone();
        let stbl_boxes = parse_boxes(&file_bytes, v_stbl.file_offset + 8, v_stbl.file_offset + v_stbl.total_size);

        // Verify `stsz`: 5 video samples with exact lengths
        let stsz = find_box(&stbl_boxes, b"stsz").unwrap().payload(&file_bytes);
        let sample_count = u32::from_be_bytes(stsz[8..12].try_into().unwrap()) as usize;
        assert_eq!(sample_count, 5);
        let sizes: Vec<usize> = (0..sample_count)
            .map(|i| u32::from_be_bytes(stsz[12 + i * 4..16 + i * 4].try_into().unwrap()) as usize)
            .collect();
        for (i, p) in video_payloads.iter().enumerate() {
            assert_eq!(sizes[i], p.len());
        }

        // Verify `stss`: keyframes at 1-based sample indices [1, 4]
        let stss = find_box(&stbl_boxes, b"stss").unwrap().payload(&file_bytes);
        let sync_count = u32::from_be_bytes(stss[4..8].try_into().unwrap()) as usize;
        assert_eq!(sync_count, 2);
        let kf1 = u32::from_be_bytes(stss[8..12].try_into().unwrap());
        let kf2 = u32::from_be_bytes(stss[12..16].try_into().unwrap());
        assert_eq!((kf1, kf2), (1, 4));

        // Verify `ctts` v1 contains negative CTS (-3000 ticks for -1 frame at 30fps on 90kHz clock)
        let ctts = find_box(&stbl_boxes, b"ctts").expect("ctts missing").payload(&file_bytes);
        assert_eq!(ctts[0], 1, "ctts must be version 1 for signed negative offsets");
        let ctts_count = u32::from_be_bytes(ctts[4..8].try_into().unwrap()) as usize;
        let mut found_neg = false;
        for i in 0..ctts_count {
            let offset = i32::from_be_bytes(ctts[12 + i * 8..16 + i * 8].try_into().unwrap());
            if offset < 0 {
                found_neg = true;
                assert_eq!(offset, -3000);
            }
        }
        assert!(found_neg, "expected negative CTS entry in ctts v1");

        // Verify `co64` offsets point directly to exact raw sample bytes inside `mdat`!
        let co64 = find_box(&stbl_boxes, b"co64").unwrap().payload(&file_bytes);
        let chunk_count = u32::from_be_bytes(co64[4..8].try_into().unwrap()) as usize;
        assert_eq!(chunk_count, 2);
        let chunk0_off = u64::from_be_bytes(co64[8..16].try_into().unwrap()) as usize;
        let chunk1_off = u64::from_be_bytes(co64[16..24].try_into().unwrap()) as usize;

        // Chunk 0 holds video samples 0, 1, 2 contiguously
        let mut cursor = chunk0_off;
        for i in 0..3 {
            assert_eq!(&file_bytes[cursor..cursor + sizes[i]], video_payloads[i].as_slice());
            cursor += sizes[i];
        }
        // Chunk 1 holds video samples 3, 4 contiguously
        let mut cursor = chunk1_off;
        for i in 3..5 {
            assert_eq!(&file_bytes[cursor..cursor + sizes[i]], video_payloads[i].as_slice());
            cursor += sizes[i];
        }

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn fragmented_mp4_is_crash_safe_with_valid_moof_mdat_and_trun_offsets() {
        let path = temp_mp4_path("fragmented");
        let cfg = default_hybrid_config(Mp4Flavor::FragmentedMp4);
        let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();

        let p0 = b"FRAG0_VIDEO_KF".to_vec();
        let p1 = b"FRAG0_VIDEO_P1".to_vec();
        let p2 = b"FRAG1_VIDEO_KF".to_vec();

        muxer.write_packet(&make_video_pkt(0, 0, true, p0.clone())).unwrap();
        muxer.write_packet(&make_video_pkt(1, 0, false, p1.clone())).unwrap();
        // Next keyframe flushes Fragment 0 immediately to disk (crash-safe even without finalize!)
        muxer.write_packet(&make_video_pkt(2, 0, true, p2.clone())).unwrap();
        assert_eq!(muxer.fragments_written(), 1);

        // Inspect on-disk bytes BEFORE finalize (simulating abrupt power loss!)
        let mid_bytes = fs::read(&path).unwrap();
        let mid_top = parse_boxes(&mid_bytes, 0, mid_bytes.len());
        assert_eq!(&mid_top[0].fourcc, b"ftyp");
        assert_eq!(&mid_top[0].payload(&mid_bytes)[0..4], b"iso6");
        assert_eq!(&mid_top[1].fourcc, b"free");
        assert_eq!(&mid_top[2].fourcc, b"moov");
        assert_eq!(&mid_top[3].fourcc, b"moof");
        assert_eq!(&mid_top[4].fourcc, b"mdat");

        // Verify `trun` data_offset from `moof` start points directly to p0 then p1!
        let moof_off = mid_top[3].file_offset;
        let moof_children = parse_boxes(&mid_bytes, moof_off + 8, moof_off + mid_top[3].total_size);
        let traf = find_box(&moof_children, b"traf").unwrap();
        let traf_children = parse_boxes(&mid_bytes, traf.file_offset + 8, traf.file_offset + traf.total_size);
        let trun = find_box(&traf_children, b"trun").unwrap().payload(&mid_bytes);
        assert_eq!(trun[0], 1, "trun must be version 1");
        let data_offset = i32::from_be_bytes(trun[8..12].try_into().unwrap()) as usize;
        let sample_start = moof_off + data_offset;
        assert_eq!(&mid_bytes[sample_start..sample_start + p0.len()], p0.as_slice());
        assert_eq!(
            &mid_bytes[sample_start + p0.len()..sample_start + p0.len() + p1.len()],
            p1.as_slice()
        );

        let stats = muxer.finalize().unwrap();
        assert!(!stats.soft_remuxed);
        assert_eq!(stats.fragments_written, 2);

        let final_bytes = fs::read(&path).unwrap();
        let final_top = parse_boxes(&final_bytes, 0, final_bytes.len());
        // ftyp, free, moov, moof, mdat, moof, mdat
        assert_eq!(final_top.len(), 7);
        assert_eq!(&final_top[5].fourcc, b"moof");
        assert_eq!(&final_top[6].fourcc, b"mdat");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn hybrid_mov_writes_qt_brand_and_soft_remuxes() {
        let path = temp_mp4_path("hybrid_mov");
        let cfg = default_hybrid_config(Mp4Flavor::HybridMov);
        let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();
        muxer.write_packet(&make_video_pkt(0, 0, true, b"MOV_FRAME".to_vec())).unwrap();
        let stats = muxer.finalize().unwrap();
        assert!(stats.soft_remuxed);

        let bytes = fs::read(&path).unwrap();
        let top = parse_boxes(&bytes, 0, bytes.len());
        assert_eq!(&top[0].fourcc, b"ftyp");
        assert_eq!(&top[0].payload(&bytes)[0..4], b"qt  ");
        assert_eq!(&top[1].fourcc, b"mdat");
        assert!(top[1].is_extended_64);
        assert_eq!(&top[2].fourcc, b"moov");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn chapter_timestamps_rebase_per_split_segment() {
        let path = temp_mp4_path("chapters_split");
        let cfg = default_hybrid_config(Mp4Flavor::HybridMp4);
        let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();

        // Simulate split segment #2 beginning at 60 seconds (frame 1800 at 30 fps)
        muxer.add_chapter("Split Boundary", 60_000_000);
        muxer.write_packet(&make_video_pkt(1800, 0, true, b"SPLIT_KF".to_vec())).unwrap();
        muxer.add_chapter("Boss Fight", 75_500_000);

        assert_eq!(muxer.chapters().len(), 2);
        assert_eq!(muxer.chapters()[0].name, "Split Boundary");
        assert_eq!(muxer.chapters()[0].pts_usec, 0);
        assert_eq!(muxer.chapters()[1].name, "Boss Fight");
        assert_eq!(muxer.chapters()[1].pts_usec, 15_500_000);

        let stats = muxer.finalize().unwrap();
        assert_eq!(stats.chapters_written, 2);

        // Verify `udta`/`chpl` box exists in finalized `moov`
        let bytes = fs::read(&path).unwrap();
        let top = parse_boxes(&bytes, 0, bytes.len());
        let moov_children = parse_boxes(&bytes, top[2].file_offset + 8, top[2].file_offset + top[2].total_size);
        let udta = find_box(&moov_children, b"udta").expect("udta missing");
        let udta_children = parse_boxes(&bytes, udta.file_offset + 8, udta.file_offset + udta.total_size);
        let chpl = find_box(&udta_children, b"chpl").expect("chpl missing");
        let p = chpl.payload(&bytes);
        assert_eq!(p[8], 2, "expected 2 chapters in chpl");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn should_split_enforces_gop_alignment_on_bytes_and_duration() {
        let path = temp_mp4_path("split_check");
        let mut cfg = default_hybrid_config(Mp4Flavor::HybridMp4);
        cfg.split_max_duration_secs = Some(2);
        cfg.split_max_bytes = Some(10_240);

        let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();
        let kf0 = make_video_pkt(0, 0, true, vec![0u8; 64]);
        assert!(!muxer.should_split(&kf0), "must not split before first packet");
        muxer.write_packet(&kf0).unwrap();

        // P-frame at t=5s exceeds duration, but NOT a keyframe -> must NOT split
        let p_late = make_video_pkt(150, 0, false, vec![0u8; 64]);
        assert!(!muxer.should_split(&p_late));

        // Keyframe at t=1s does not exceed 2s duration or 10 KiB byte limit
        let kf_early = make_video_pkt(30, 0, true, vec![0u8; 16]);
        assert!(!muxer.should_split(&kf_early));

        // Keyframe at t=2s exceeds duration limit -> triggers split
        let kf_late = make_video_pkt(60, 0, true, vec![0u8; 16]); // 2.0s elapsed
        assert!(muxer.should_split(&kf_late));

        let _ = muxer.finalize().unwrap();
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn all_video_and_audio_codecs_mux_and_invalid_config_rejected() {
        let empty_path = temp_mp4_path("invalid_empty");
        let bad_cfg = HybridMp4Config {
            flavor: Mp4Flavor::HybridMp4,
            video: None,
            audio_tracks: vec![],
            creation_time_mac_secs: 0,
            split_max_bytes: None,
            split_max_duration_secs: None,
        };
        assert!(HybridMp4Muxer::create(&empty_path, bad_cfg).is_err());

        for vcodec in [
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Av1,
            VideoCodec::Mjpeg,
            VideoCodec::RawRgba,
        ] {
            let path = temp_mp4_path("all_codecs");
            let cfg = HybridMp4Config {
                flavor: Mp4Flavor::HybridMp4,
                video: Some(Mp4VideoTrackConfig {
                    width: 640,
                    height: 360,
                    fps_num: 30,
                    fps_den: 1,
                    codec: vcodec,
                    extra_data: vec![],
                }),
                audio_tracks: vec![
                    Mp4AudioTrackConfig {
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Aac,
                        extra_data: vec![],
                    },
                    Mp4AudioTrackConfig {
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Opus,
                        extra_data: vec![],
                    },
                    Mp4AudioTrackConfig {
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::PcmS16,
                        extra_data: vec![],
                    },
                    Mp4AudioTrackConfig {
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::PcmF32,
                        extra_data: vec![],
                    },
                ],
                creation_time_mac_secs: 100,
                split_max_bytes: None,
                split_max_duration_secs: None,
            };
            let mut muxer = HybridMp4Muxer::create(&path, cfg).unwrap();
            muxer.write_packet(&make_video_pkt(0, 0, true, b"VID".to_vec())).unwrap();
            for t in 0..4 {
                muxer.write_packet(&make_audio_pkt(t, 0, b"AUD".to_vec())).unwrap();
            }
            let stats = muxer.finalize().unwrap();
            assert_eq!(stats.packets_written, 5);
            let _ = fs::remove_file(&path);
        }
    }
}
