//! Real cross-platform H.264 software encoder powered by an `ffmpeg` (`libx264`) subprocess.
//!
//! Used on Linux, macOS, and as a software fallback on Windows whenever hardware Media Foundation
//! encoding is not active. Streams packed RGBA8 frames over `stdin`, reads Annex-B H.264 NAL units
//! on a dedicated background reader thread, splits the bitstream into per-frame Access Units, and
//! constructs a valid ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`) by probing the
//! SPS/PPS headers at encoder initialization time.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::encoder::{RateControl, VideoEncoder, VideoEncoderConfig};
use crate::error::{MediaError, MediaResult};
use crate::packet::{
    EncoderPacket, PacketKind, VideoCodec, parse_avc_nal_priority, split_annexb_nalus,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Windows `CREATE_NO_WINDOW` flag so background `ffmpeg` subprocesses never flash a console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Active `ffmpeg` child process, stdin pipe, and background Annex-B reader thread.
struct RunningFfmpeg {
    child: Child,
    stdin: Option<ChildStdin>,
    au_rx: mpsc::Receiver<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
}

impl RunningFfmpeg {
    fn shutdown(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RunningFfmpeg {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Real H.264 video encoder backed by `ffmpeg` (`libx264`).
///
/// Implements [`VideoEncoder`] so it plugs directly into [`crate::RecordingSession`],
/// [`crate::ReplayBuffer`], and [`crate::HybridMp4Muxer`].
pub struct FfmpegH264Encoder {
    config: VideoEncoderConfig,
    sps_nalu: Vec<u8>,
    pps_nalu: Vec<u8>,
    extra_data: Vec<u8>,
    process: Option<RunningFfmpeg>,
    pending_timestamps: VecDeque<(i64, i64)>,
    emitted_count: u64,
}

impl FfmpegH264Encoder {
    /// Creates a new `ffmpeg` (`libx264`) H.264 encoder for `config`.
    ///
    /// Probes SPS and PPS headers by encoding one black frame at construction so
    /// [`Self::avcc_extradata`] and [`VideoEncoder::extra_data`] are immediately available
    /// before the first live video frame is encoded.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidConfig`] for invalid dimensions/FPS, or
    /// [`MediaError::Encoder`] if `ffmpeg` or `libx264` is unavailable or fails to initialize.
    pub fn new(mut config: VideoEncoderConfig) -> MediaResult<Self> {
        config.validate()?;
        config.codec = VideoCodec::H264;

        let (sps_nalu, pps_nalu) = probe_sps_pps(&config)?;

        let mut extra_data = Vec::with_capacity(8 + sps_nalu.len() + pps_nalu.len());
        extra_data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        extra_data.extend_from_slice(&sps_nalu);
        extra_data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        extra_data.extend_from_slice(&pps_nalu);

        let process = spawn_streaming_ffmpeg(&config)?;

        Ok(Self {
            config,
            sps_nalu,
            pps_nalu,
            extra_data,
            process: Some(process),
            pending_timestamps: VecDeque::with_capacity(16),
            emitted_count: 0,
        })
    }

    /// Returns the raw SPS NAL unit bytes (without Annex-B start code).
    #[must_use]
    pub fn sps_nalu(&self) -> &[u8] {
        &self.sps_nalu
    }

    /// Returns the raw PPS NAL unit bytes (without Annex-B start code).
    #[must_use]
    pub fn pps_nalu(&self) -> &[u8] {
        &self.pps_nalu
    }

    /// Builds an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`) from
    /// this encoder's probed SPS and PPS NAL units.
    #[must_use]
    pub fn avcc_extradata(&self) -> Vec<u8> {
        build_avcc_record(&self.sps_nalu, &self.pps_nalu)
    }

    /// Converts one Annex-B access unit into an [`EncoderPacket`] using the oldest queued
    /// `(pts, timestamp_usec)` pair.
    fn make_packet(&mut self, au: Vec<u8>) -> EncoderPacket {
        let (pts, ts_usec) = self.pending_timestamps.pop_front().unwrap_or((0, 0));
        let (keyframe, priority) = parse_avc_nal_priority(&au);
        EncoderPacket {
            data: Arc::from(au),
            kind: PacketKind::Video,
            track_idx: 0,
            pts,
            dts: pts,
            timebase_num: self.config.fps_den,
            timebase_den: self.config.fps_num,
            dts_usec: ts_usec,
            sys_dts_usec: ts_usec,
            keyframe,
            priority,
            drop_priority: priority,
        }
    }
}

impl VideoEncoder for FfmpegH264Encoder {
    fn codec(&self) -> VideoCodec {
        VideoCodec::H264
    }

    fn config(&self) -> &VideoEncoderConfig {
        &self.config
    }

    fn extra_data(&self) -> &[u8] {
        &self.extra_data
    }

    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        pts: i64,
        timestamp_usec: i64,
    ) -> MediaResult<Vec<EncoderPacket>> {
        let expected = (self.config.width as usize)
            .checked_mul(self.config.height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| MediaError::InvalidConfig("RGBA buffer size overflow".into()))?;
        if rgba.len() != expected {
            return Err(MediaError::Encoder(format!(
                "expected {expected} RGBA bytes for {}x{}, got {}",
                self.config.width,
                self.config.height,
                rgba.len()
            )));
        }

        // Respawn automatically if `flush()` previously drained and closed the subprocess.
        if self.process.is_none() {
            self.process = Some(spawn_streaming_ffmpeg(&self.config)?);
            self.emitted_count = 0;
        }

        let proc = self
            .process
            .as_mut()
            .ok_or_else(|| MediaError::Encoder("ffmpeg encoder process not running".into()))?;
        let stdin = proc
            .stdin
            .as_mut()
            .ok_or_else(|| MediaError::Encoder("ffmpeg encoder stdin already closed".into()))?;

        stdin.write_all(rgba).map_err(|err| {
            MediaError::Encoder(format!("failed to write RGBA frame to ffmpeg stdin: {err}"))
        })?;
        stdin.flush().map_err(|err| {
            MediaError::Encoder(format!("failed to flush ffmpeg stdin: {err}"))
        })?;

        self.pending_timestamps.push_back((pts, timestamp_usec));

        let mut ready = Vec::new();
        while let Ok(au) = proc.au_rx.try_recv() {
            ready.push(au);
        }
        // When startup frames are still warming up in the ffmpeg pipe (e.g. Replay Buffer or
        // rapid ticks), wait briefly once the second frame is submitted so the initial IDR
        // keyframe is surfaced promptly instead of sitting in the OS pipe buffer.
        if ready.is_empty() && self.emitted_count == 0 && self.pending_timestamps.len() >= 2 {
            if let Ok(au) = proc.au_rx.recv_timeout(Duration::from_millis(250)) {
                ready.push(au);
                while let Ok(more) = proc.au_rx.try_recv() {
                    ready.push(more);
                }
            }
        }

        let mut packets = Vec::with_capacity(ready.len());
        for au in ready {
            self.emitted_count = self.emitted_count.saturating_add(1);
            packets.push(self.make_packet(au));
        }
        Ok(packets)
    }

    fn update_bitrate(&mut self, bitrate_kbps: u32) -> MediaResult<()> {
        if bitrate_kbps == 0 {
            return Err(MediaError::InvalidConfig(
                "video bitrate_kbps must be > 0".into(),
            ));
        }
        self.config.bitrate_kbps = bitrate_kbps;
        Ok(())
    }

    fn flush(&mut self) -> MediaResult<Vec<EncoderPacket>> {
        let Some(mut proc) = self.process.take() else {
            return Ok(Vec::new());
        };

        // Close stdin so ffmpeg flushes its internal frame queue and terminates cleanly.
        drop(proc.stdin.take());

        if let Some(reader) = proc.reader.take() {
            let _ = reader.join();
        }
        let _ = proc.child.wait();

        let mut drained = Vec::new();
        while let Ok(au) = proc.au_rx.try_recv() {
            drained.push(au);
        }

        let mut packets = Vec::with_capacity(drained.len());
        for au in drained {
            packets.push(self.make_packet(au));
        }
        self.pending_timestamps.clear();
        Ok(packets)
    }
}

/// Builds the common `ffmpeg` CLI arguments for raw RGBA -> Annex-B `libx264` encoding.
fn build_ffmpeg_h264_args(config: &VideoEncoderConfig, one_frame_probe: bool) -> Vec<String> {
    let size = format!("{}x{}", config.width, config.height);
    let framerate = format!("{}/{}", config.fps_num, config.fps_den);
    let keyint = if config.keyint_secs == 0 {
        (u64::from(config.fps_num) * 2 / u64::from(config.fps_den.max(1))).max(1)
    } else {
        (u64::from(config.keyint_secs) * u64::from(config.fps_num) / u64::from(config.fps_den.max(1)))
            .max(1)
    };
    let bitrate_kbps = config.bitrate_kbps.max(250);

    let mut args = vec![
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "error".to_owned(),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-pixel_format".to_owned(),
        "rgba".to_owned(),
        "-video_size".to_owned(),
        size,
        "-framerate".to_owned(),
        framerate,
        "-i".to_owned(),
        "pipe:0".to_owned(),
        "-c:v".to_owned(),
        "libx264".to_owned(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-preset".to_owned(),
        "veryfast".to_owned(),
        "-tune".to_owned(),
        "zerolatency".to_owned(),
        "-profile:v".to_owned(),
        "high".to_owned(),
        "-bf".to_owned(),
        "0".to_owned(),
        "-g".to_owned(),
        keyint.to_string(),
        "-x264-params".to_owned(),
        "aud=1".to_owned(),
    ];

    match config.rate_control {
        RateControl::Cbr => {
            args.extend([
                "-b:v".to_owned(),
                format!("{bitrate_kbps}k"),
                "-maxrate".to_owned(),
                format!("{bitrate_kbps}k"),
                "-bufsize".to_owned(),
                format!("{}k", bitrate_kbps.saturating_mul(2)),
            ]);
        }
        RateControl::Vbr => {
            args.extend([
                "-b:v".to_owned(),
                format!("{bitrate_kbps}k"),
                "-maxrate".to_owned(),
                format!("{}k", bitrate_kbps.saturating_mul(3) / 2),
                "-bufsize".to_owned(),
                format!("{}k", bitrate_kbps.saturating_mul(2)),
            ]);
        }
        RateControl::Crf => {
            args.extend([
                "-crf".to_owned(),
                "20".to_owned(),
                "-maxrate".to_owned(),
                format!("{bitrate_kbps}k"),
                "-bufsize".to_owned(),
                format!("{}k", bitrate_kbps.saturating_mul(2)),
            ]);
        }
        RateControl::Cqp => {
            args.extend(["-qp".to_owned(), "20".to_owned()]);
        }
    }

    if one_frame_probe {
        args.extend(["-frames:v".to_owned(), "1".to_owned()]);
    }

    args.extend([
        "-flush_packets".to_owned(),
        "1".to_owned(),
        "-f".to_owned(),
        "h264".to_owned(),
        "pipe:1".to_owned(),
    ]);
    args
}

/// Builds a `Command` for `ffmpeg` with console-window suppression on Windows.
fn ffmpeg_command(args: &[String]) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Probes SPS and PPS NAL units by encoding a single black RGBA frame via `ffmpeg` (`libx264`).
fn probe_sps_pps(config: &VideoEncoderConfig) -> MediaResult<(Vec<u8>, Vec<u8>)> {
    let args = build_ffmpeg_h264_args(config, true);
    let mut child = ffmpeg_command(&args).spawn().map_err(|err| {
        MediaError::Encoder(format!(
            "failed to spawn ffmpeg for H.264 SPS/PPS probe (is ffmpeg on PATH?): {err}"
        ))
    })?;

    let frame_bytes = (config.width as usize)
        .checked_mul(config.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| MediaError::InvalidConfig("probe frame size overflow".into()))?;
    let black = vec![0u8; frame_bytes];

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&black);
        let _ = stdin.flush();
    }

    let output = child.wait_with_output().map_err(|err| {
        MediaError::Encoder(format!("ffmpeg H.264 probe wait failed: {err}"))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(MediaError::Encoder(format!(
            "ffmpeg libx264 probe exited with {}: {stderr}",
            output.status
        )));
    }

    extract_sps_pps_from_annexb(&output.stdout).ok_or_else(|| {
        MediaError::Encoder(
            "ffmpeg libx264 probe output did not contain both SPS and PPS NAL units".into(),
        )
    })
}

/// Spawns the long-lived streaming `ffmpeg` process and its Annex-B Access Unit reader thread.
fn spawn_streaming_ffmpeg(config: &VideoEncoderConfig) -> MediaResult<RunningFfmpeg> {
    let args = build_ffmpeg_h264_args(config, false);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|err| {
        MediaError::Encoder(format!("failed to spawn ffmpeg libx264 encoder: {err}"))
    })?;

    let stdin = child.stdin.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        MediaError::Encoder("ffmpeg stdin pipe unavailable".into())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        MediaError::Encoder("ffmpeg stdout pipe unavailable".into())
    })?;

    let (au_tx, au_rx) = mpsc::channel::<Vec<u8>>();
    let reader = thread::Builder::new()
        .name("robs-ffmpeg-h264-reader".into())
        .spawn(move || {
            read_annexb_access_units(stdout, &au_tx);
        })
        .map_err(|err| {
            let _ = child.kill();
            let _ = child.wait();
            MediaError::Encoder(format!("failed to spawn ffmpeg stdout reader thread: {err}"))
        })?;

    Ok(RunningFfmpeg {
        child,
        stdin: Some(stdin),
        au_rx,
        reader: Some(reader),
    })
}

/// Extracts the first SPS (NAL type 7) and PPS (NAL type 8) from an Annex-B bitstream.
pub(crate) fn extract_sps_pps_from_annexb(annexb: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    for nalu in split_annexb_nalus(annexb) {
        let Some(&hdr) = nalu.first() else {
            continue;
        };
        match hdr & 0x1F {
            7 if sps.is_none() => sps = Some(nalu.to_vec()),
            8 if pps.is_none() => pps = Some(nalu.to_vec()),
            _ => {}
        }
        if sps.is_some() && pps.is_some() {
            break;
        }
    }
    Some((sps?, pps?))
}

/// Builds a standard ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`) box payload
/// from raw SPS and PPS NAL units (without start codes).
#[must_use]
pub fn build_avcc_record(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let profile = sps.get(1).copied().unwrap_or(100);
    let compat = sps.get(2).copied().unwrap_or(0);
    let level = sps.get(3).copied().unwrap_or(40);

    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    out.push(1); // configurationVersion
    out.push(profile); // AVCProfileIndication
    out.push(compat); // profile_compatibility
    out.push(level); // AVCLevelIndication
    out.push(0xFF); // lengthSizeMinusOne = 3 (4-byte NAL lengths)
    out.push(0xE1); // numOfSequenceParameterSets = 1
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1); // numOfPictureParameterSets = 1
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

/// Incremental Annex-B byte-stream parser that splits an H.264 stream into per-frame Access Units.
struct AnnexBAuSplitter {
    buf: Vec<u8>,
    current_au: Vec<u8>,
    has_vcl: bool,
}

impl AnnexBAuSplitter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            current_au: Vec::with_capacity(64 * 1024),
            has_vcl: false,
        }
    }

    /// Feeds newly read bytes and invokes `emit` for every completed Access Unit.
    fn push_bytes(&mut self, data: &[u8], emit: &mut impl FnMut(Vec<u8>)) {
        self.buf.extend_from_slice(data);
        self.drain_nalus(false, emit);
    }

    /// Flushes any trailing NAL unit and Access Unit at end-of-stream.
    fn finish(&mut self, emit: &mut impl FnMut(Vec<u8>)) {
        self.drain_nalus(true, emit);
        if !self.current_au.is_empty() && self.has_vcl {
            emit(std::mem::take(&mut self.current_au));
            self.has_vcl = false;
        }
    }

    fn drain_nalus(&mut self, eof: bool, emit: &mut impl FnMut(Vec<u8>)) {
        loop {
            let Some((first_pos, first_len)) = find_start_code(&self.buf, 0) else {
                if eof {
                    self.buf.clear();
                } else if self.buf.len() > 3 {
                    // Keep up to 3 trailing bytes in case a start code spans read chunks.
                    let drain_len = self.buf.len() - 3;
                    self.buf.drain(..drain_len);
                }
                return;
            };

            let nalu_start = first_pos + first_len;
            match find_start_code(&self.buf, nalu_start) {
                Some((next_pos, _next_len)) => {
                    if next_pos > nalu_start {
                        let nalu = self.buf[nalu_start..next_pos].to_vec();
                        self.push_nalu(&nalu, emit);
                    }
                    self.buf.drain(..next_pos);
                }
                None => {
                    if eof {
                        if nalu_start < self.buf.len() {
                            let nalu = self.buf[nalu_start..].to_vec();
                            self.push_nalu(&nalu, emit);
                        }
                        self.buf.clear();
                    } else if first_pos > 0 {
                        self.buf.drain(..first_pos);
                    }
                    return;
                }
            }
        }
    }

    fn push_nalu(&mut self, nalu: &[u8], emit: &mut impl FnMut(Vec<u8>)) {
        let Some(&hdr) = nalu.first() else {
            return;
        };
        let nal_type = hdr & 0x1F;
        let is_vcl = matches!(nal_type, 1..=5);

        // ITU-T H.264 §7.4.1.2.4 access unit boundary detection:
        // After a VCL slice has been seen, an AUD (9), SPS (7), PPS (8), SEI (6),
        // prefix/subset (14..=18), or a new VCL slice starting at macroblock 0
        // (`first_mb_in_slice == 0` -> MSB of byte 1 is `1`) starts the next Access Unit.
        let starts_new_au = self.has_vcl
            && match nal_type {
                6 | 7 | 8 | 9 | 14..=18 => true,
                1..=5 => nalu.get(1).is_some_and(|&b| (b & 0x80) != 0),
                _ => false,
            };

        if starts_new_au && !self.current_au.is_empty() {
            emit(std::mem::take(&mut self.current_au));
            self.has_vcl = false;
        }

        // Skip AUD NAL units from stored samples (not required inside MP4 AVCC samples,
        // and stripping them keeps frame payloads compact while still using AUDs for exact splitting).
        if nal_type == 9 {
            return;
        }

        self.current_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        self.current_au.extend_from_slice(nalu);
        if is_vcl {
            self.has_vcl = true;
        }
    }
}

/// Finds the next Annex-B start code (`00 00 00 01` or `00 00 01`) starting at `from`.
fn find_start_code(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    if buf.len() < from + 3 {
        return None;
    }
    let mut i = from;
    while i + 3 <= buf.len() {
        if i + 4 <= buf.len()
            && buf[i] == 0x00
            && buf[i + 1] == 0x00
            && buf[i + 2] == 0x00
            && buf[i + 3] == 0x01
        {
            return Some((i, 4));
        }
        if buf[i] == 0x00 && buf[i + 1] == 0x00 && buf[i + 2] == 0x01 {
            return Some((i, 3));
        }
        i += 1;
    }
    None
}

/// Reads raw Annex-B bytes from `stdout`, splits them into per-frame Access Units, and sends
/// each Access Unit on `tx`.
fn read_annexb_access_units<R: Read>(mut reader: R, tx: &mpsc::Sender<Vec<u8>>) {
    let mut splitter = AnnexBAuSplitter::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let mut closed = false;
                splitter.push_bytes(&chunk[..n], &mut |au| {
                    if tx.send(au).is_err() {
                        closed = true;
                    }
                });
                if closed {
                    return;
                }
            }
            Err(_) => break,
        }
    }
    splitter.finish(&mut |au| {
        let _ = tx.send(au);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{AudioEncoder, AudioEncoderConfig, PcmS16AudioEncoder};
    use crate::mp4_mux::{HybridMp4Config, Mp4AudioTrackConfig, Mp4Flavor, Mp4VideoTrackConfig};
    use crate::output::RecordingSession;
    use crate::packet::AudioCodec;
    use robs_core::types::SpeakerLayout;

    #[test]
    fn annexb_au_splitter_splits_keyframes_and_pframes_across_chunk_boundaries() {
        // Frame 0: AUD + SPS + PPS + IDR; Frame 1: AUD + non-IDR; Frame 2: non-IDR (no AUD, first_mb=0)
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x10]); // AUD
        stream.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F]); // SPS
        stream.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // PPS
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]); // IDR
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x30]); // AUD
        stream.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9A, 0x01, 0x02]); // P-slice
        stream.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9B, 0x03, 0x04]); // P-slice (MSB=1 -> first_mb=0)

        // Feed 3 bytes at a time to stress-test split start codes across buffer boundaries.
        let mut splitter = AnnexBAuSplitter::new();
        let mut aus = Vec::new();
        for piece in stream.chunks(3) {
            splitter.push_bytes(piece, &mut |au| aus.push(au));
        }
        splitter.finish(&mut |au| aus.push(au));

        assert_eq!(aus.len(), 3);
        assert!(parse_avc_nal_priority(&aus[0]).0, "AU 0 must be IDR keyframe");
        assert!(!parse_avc_nal_priority(&aus[1]).0, "AU 1 must be non-IDR");
        assert!(!parse_avc_nal_priority(&aus[2]).0, "AU 2 must be non-IDR");
    }

    #[test]
    fn build_avcc_record_encodes_profile_level_and_sps_pps_lengths() {
        let sps = [0x67, 0x64, 0x00, 0x28, 0xAC];
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let avcc = build_avcc_record(&sps, &pps);
        assert_eq!(avcc[0], 1);
        assert_eq!(avcc[1], 0x64); // High profile (100)
        assert_eq!(avcc[2], 0x00);
        assert_eq!(avcc[3], 0x28); // Level 4.0
        assert_eq!(avcc[4], 0xFF); // 4-byte NAL length prefix
        assert_eq!(avcc[5], 0xE1); // 1 SPS
        assert_eq!(u16::from_be_bytes([avcc[6], avcc[7]]) as usize, sps.len());
        assert_eq!(&avcc[8..8 + sps.len()], &sps);
    }

    #[test]
    fn encodes_real_pictures_at_720p() {
        let cfg = VideoEncoderConfig {
            width: 1280,
            height: 720,
            fps_num: 60,
            fps_den: 1,
            bitrate_kbps: 4_000,
            keyint_secs: 2,
            rate_control: RateControl::Cbr,
            codec: VideoCodec::H264,
        };
        let Ok(mut enc) = FfmpegH264Encoder::new(cfg) else {
            // Skip cleanly when ffmpeg/libx264 is not installed on the host.
            return;
        };

        let mut frame = vec![0u8; 1280 * 720 * 4];
        let mut all_pkts = Vec::new();
        for i in 0..180i64 {
            // Paint a moving green/blue bar so real picture complexity is encoded.
            let x_band = ((i as usize) * 6) % 1200;
            for y in 0..720usize {
                let row = y * 1280 * 4;
                for x in x_band..(x_band + 64).min(1280) {
                    let off = row + x * 4;
                    frame[off] = 0;
                    frame[off + 1] = 255;
                    frame[off + 2] = 90;
                    frame[off + 3] = 255;
                }
            }
            let ts_usec = (i * 1_000_000) / 60;
            all_pkts.extend(enc.encode_rgba(&frame, i, ts_usec).expect("encode frame"));
        }
        all_pkts.extend(enc.flush().expect("flush encoder"));

        assert_eq!(all_pkts.len(), 180, "must emit one access unit per input frame");
        assert!(all_pkts[0].keyframe, "first frame must be an IDR keyframe");
        // Real encoded 720p frames are much larger than synthetic 11-byte dummy slices.
        assert!(
            all_pkts[0].data.len() > 200,
            "IDR frame should contain real coded picture data, got {} bytes",
            all_pkts[0].data.len()
        );
    }

    #[test]
    fn records_playable_hybrid_mp4_with_sowt_audio() {
        let cfg = VideoEncoderConfig {
            width: 320,
            height: 180,
            fps_num: 30,
            fps_den: 1,
            bitrate_kbps: 1_500,
            keyint_secs: 1,
            rate_control: RateControl::Cbr,
            codec: VideoCodec::H264,
        };
        let Ok(mut v_enc) = FfmpegH264Encoder::new(cfg.clone()) else {
            return;
        };
        let mut a_enc = PcmS16AudioEncoder::new(AudioEncoderConfig {
            sample_rate: 48_000,
            speakers: SpeakerLayout::Stereo,
            bitrate_kbps: 160,
            codec: AudioCodec::PcmS16,
        })
        .expect("pcm encoder");

        let out_path = std::env::temp_dir().join(format!(
            "robs_ffmpeg_h264_test_{}.mp4",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&out_path);

        let mp4_cfg = HybridMp4Config {
            flavor: Mp4Flavor::HybridMp4,
            video: Some(Mp4VideoTrackConfig {
                width: cfg.width,
                height: cfg.height,
                fps_num: cfg.fps_num,
                fps_den: cfg.fps_den,
                codec: VideoCodec::H264,
                extra_data: v_enc.avcc_extradata(),
            }),
            audio_tracks: vec![Mp4AudioTrackConfig {
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::PcmS16,
                extra_data: Vec::new(),
            }],
            creation_time_mac_secs: 0,
            split_max_bytes: None,
            split_max_duration_secs: None,
        };

        let mut session = RecordingSession::start_mp4(&out_path, mp4_cfg).expect("start mp4");

        // Solid green-teal frame: R=0, G=255, B=90, A=255.
        let mut frame = vec![0u8; 320 * 180 * 4];
        for px in frame.chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 255;
            px[2] = 90;
            px[3] = 255;
        }

        // 2 seconds = 60 video frames + 60 audio chunks (1600 samples each = 1/30s at 48kHz).
        let audio_l = vec![0.1_f32; 1600];
        let audio_r = vec![-0.1_f32; 1600];
        for i in 0..60i64 {
            let ts_usec = (i * 1_000_000) / 30;
            for pkt in v_enc.encode_rgba(&frame, i, ts_usec).expect("encode video") {
                session.push_packet(pkt).expect("push video");
            }
            for pkt in a_enc
                .encode_planar(&[audio_l.clone(), audio_r.clone()], i * 1600, ts_usec)
                .expect("encode audio")
            {
                session.push_packet(pkt).expect("push audio");
            }
        }
        for pkt in v_enc.flush().expect("flush video") {
            session.push_packet(pkt).expect("push flushed video");
        }
        let summary = session.stop().expect("finalize mp4");
        assert!(summary.total_bytes > 2_000);

        // Verify with ffprobe when installed: valid High-profile H.264, 60 frames, pcm_s16le (sowt) audio.
        if let Ok(probe) = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,profile,nb_frames",
                "-of",
                "default=noprint_wrappers=1",
                out_path.to_str().unwrap(),
            ])
            .output()
        {
            assert!(
                probe.status.success(),
                "ffprobe failed: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            let stdout = String::from_utf8_lossy(&probe.stdout);
            assert!(stdout.contains("codec_name=h264"), "stdout={stdout}");
            assert!(stdout.contains("profile=High"), "stdout={stdout}");
            assert!(stdout.contains("nb_frames=60"), "stdout={stdout}");
            assert!(stdout.contains("codec_name=pcm_s16le"), "stdout={stdout}");
        }

        // Decode with ffmpeg to verify zero decode errors and check decoded RGB color matches (0,255,90).
        if let Ok(dec) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                out_path.to_str().unwrap(),
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "pipe:1",
            ])
            .output()
        {
            assert!(
                dec.status.success(),
                "ffmpeg decode failed: {}",
                String::from_utf8_lossy(&dec.stderr)
            );
            let stderr = String::from_utf8_lossy(&dec.stderr);
            assert!(stderr.trim().is_empty(), "decode warnings/errors: {stderr}");
            assert_eq!(dec.stdout.len(), 320 * 180 * 3);
            let mid = (90 * 320 + 160) * 3;
            let (r, g, b) = (dec.stdout[mid], dec.stdout[mid + 1], dec.stdout[mid + 2]);
            assert!(
                r < 20 && g > 230 && (65..=115).contains(&b),
                "decoded pixel ({r},{g},{b}) did not match expected ~(0,255,90)"
            );
        }

        let _ = std::fs::remove_file(&out_path);
    }
}
