//! Hardware-accelerated Windows Media Foundation MP4 recorder (`H.264` + `AAC`)
//! and OBS Studio filename pattern formatter.
//!
//! On Windows, [`MfMp4Recorder`] runs a dedicated non-blocking background thread
//! backed by Media Foundation's `IMFSinkWriter` with hardware transforms enabled
//! (`MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`), automatically engaging NVIDIA
//! NVENC, Intel Quick Sync Video, or AMD AMF when available and seamlessly
//! falling back to Microsoft's built-in software H.264 encoder when needed.
//!
//! Video frames are accepted as either pre-converted BT.709 limited-range `NV12`
//! buffers (zero CPU conversion cost when produced by `robs-gpu`'s `nv12_pack.wgsl`
//! shader) or tightly packed 8-bit `RGBA` buffers converted on the encoder thread
//! into BT.709 limited-range `NV12`. Planar `f32` audio is interleaved into 16-bit
//! PCM and encoded to `AAC-LC`.

use std::path::PathBuf;
#[cfg(windows)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
#[cfg(windows)]
use std::thread::JoinHandle;
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Formats an OBS Studio recording filename pattern using the current local
/// wall-clock time and sanitizes characters forbidden in filesystem paths.
///
/// Supported OBS Studio tokens:
/// - `%CCYY`: 4-digit year (e.g. `2026`)
/// - `%YY`: 2-digit year (e.g. `26`)
/// - `%MM`: 2-digit month (`01`..=`12`)
/// - `%DD`: 2-digit day of month (`01`..=`31`)
/// - `%hh`: 2-digit hour in 24-hour format (`00`..=`23`)
/// - `%mm`: 2-digit minute (`00`..=`59`)
/// - `%ss`: 2-digit second (`00`..=`59`)
///
/// Any forbidden filename characters (`:`, `*`, `?`, `<`, `>`, `|`, `/`, `\`,
/// `"`) or ASCII control characters are replaced with `_`.
pub fn format_obs_filename(pattern: &str) -> String {
    let (year, month, day, hour, minute, second) = current_wall_clock_parts();
    format_obs_filename_parts(pattern, year, month, day, hour, minute, second)
}

/// Formats an OBS filename pattern using explicit date/time components and
/// sanitizes forbidden path characters.
fn format_obs_filename_parts(
    pattern: &str,
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
) -> String {
    let mut expanded = String::with_capacity(pattern.len() + 16);
    let bytes = pattern.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            let rest = &pattern[i..];
            if rest.starts_with("%CCYY") {
                expanded.push_str(&format!("{year:04}"));
                i += 5;
                continue;
            } else if rest.starts_with("%YY") {
                expanded.push_str(&format!("{:02}", year % 100));
                i += 3;
                continue;
            } else if rest.starts_with("%MM") {
                expanded.push_str(&format!("{month:02}"));
                i += 3;
                continue;
            } else if rest.starts_with("%DD") {
                expanded.push_str(&format!("{day:02}"));
                i += 3;
                continue;
            } else if rest.starts_with("%hh") {
                expanded.push_str(&format!("{hour:02}"));
                i += 3;
                continue;
            } else if rest.starts_with("%mm") {
                expanded.push_str(&format!("{minute:02}"));
                i += 3;
                continue;
            } else if rest.starts_with("%ss") {
                expanded.push_str(&format!("{second:02}"));
                i += 3;
                continue;
            }
        }

        // Advance one UTF-8 scalar value.
        let ch = pattern[i..].chars().next().unwrap();
        expanded.push(ch);
        i += ch.len_utf8();
    }

    sanitize_filename(&expanded)
}

/// Replaces characters forbidden in Windows/POSIX filenames with `_`.
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, ':' | '*' | '?' | '<' | '>' | '|' | '/' | '\\' | '"') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Returns `(year, month, day, hour, minute, second)` in local time on Windows
/// or UTC civil time on non-Windows platforms.
#[cfg(windows)]
fn current_wall_clock_parts() -> (u16, u16, u16, u16, u16, u16) {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: `GetLocalTime` is a pure Win32 value-returning call with no
    // invariants beyond OS initialization.
    let st = unsafe { GetLocalTime() };
    (
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond,
    )
}

/// Returns `(year, month, day, hour, minute, second)` in UTC using civil date
/// conversion from [`SystemTime::now`].
#[cfg(not(windows))]
fn current_wall_clock_parts() -> (u16, u16, u16, u16, u16, u16) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = (rem / 3600) as u16;
    let minute = ((rem % 3600) / 60) as u16;
    let second = (rem % 60) as u16;

    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = (if month <= 2 { y + 1 } else { y }).clamp(0, u16::MAX as i64) as u16;

    (year, month, day, hour, minute, second)
}

/// Converts an 8-bit `RGBA` frame into BT.709 limited-range `NV12`
/// (`Y` plane followed by interleaved `UV` 4:2:0 chroma plane).
///
/// `dst_w` and `dst_h` must be even and at least `2`. When `src_w != dst_w` or
/// `src_h != dst_h`, nearest-neighbor scaling is applied automatically so
/// dynamic canvas/source resizes never disrupt the encoder.
///
/// The output buffer `out` is resized to `dst_w * dst_h * 3 / 2` bytes.
pub fn rgba_to_nv12(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out: &mut Vec<u8>,
) {
    let dw = (dst_w.max(2) & !1) as usize;
    let dh = (dst_h.max(2) & !1) as usize;
    let y_size = dw * dh;
    let uv_size = y_size / 2;
    let total = y_size + uv_size;

    out.resize(total, 0);
    let (y_plane, uv_plane) = out.split_at_mut(y_size);

    let sw = src_w as usize;
    let sh = src_h as usize;
    let required = sw.saturating_mul(sh).saturating_mul(4);
    if sw == 0 || sh == 0 || rgba.len() < required {
        // Fill with valid BT.709 studio black (Y=16, U=128, V=128).
        y_plane.fill(16);
        uv_plane.fill(128);
        return;
    }

    if sw == dw && sh == dh {
        // Process 2x2 pixel blocks directly in a tight cache-friendly integer loop without
        // spawning OS threads per frame (hardware GPU NV12 packing handles the primary path).
        let stride = dw * 4;
        let total_row_pairs = dh / 2;
        for row_pair in 0..total_row_pairs {
            let y0 = row_pair * 2;
            let y1 = y0 + 1;

            let src_row0 = &rgba[y0 * stride..(y0 + 1) * stride];
            let src_row1 = &rgba[y1 * stride..(y1 + 1) * stride];

            let y_pair = &mut y_plane[row_pair * 2 * dw..(row_pair * 2 + 2) * dw];
            let (y_row0, y_row1) = y_pair.split_at_mut(dw);
            let uv_row = &mut uv_plane[row_pair * dw..(row_pair + 1) * dw];

            for col_pair in 0..(dw / 2) {
                let x0 = col_pair * 2;
                let x1 = x0 + 1;
                let i0 = x0 * 4;
                let i1 = x1 * 4;

                let (r00, g00, b00) = (
                    src_row0[i0] as i32,
                    src_row0[i0 + 1] as i32,
                    src_row0[i0 + 2] as i32,
                );
                let (r01, g01, b01) = (
                    src_row0[i1] as i32,
                    src_row0[i1 + 1] as i32,
                    src_row0[i1 + 2] as i32,
                );
                let (r10, g10, b10) = (
                    src_row1[i0] as i32,
                    src_row1[i0 + 1] as i32,
                    src_row1[i0 + 2] as i32,
                );
                let (r11, g11, b11) = (
                    src_row1[i1] as i32,
                    src_row1[i1 + 1] as i32,
                    src_row1[i1 + 2] as i32,
                );

                y_row0[x0] = rgb_to_y_bt709(r00, g00, b00);
                y_row0[x1] = rgb_to_y_bt709(r01, g01, b01);
                y_row1[x0] = rgb_to_y_bt709(r10, g10, b10);
                y_row1[x1] = rgb_to_y_bt709(r11, g11, b11);

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                uv_row[x0] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
                uv_row[x1] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
            }
        }
    } else {
        // Scaled path: nearest-neighbor map from source dimensions to destination.
        let src_stride = sw * 4;
        for row_pair in 0..(dh / 2) {
            let y0 = row_pair * 2;
            let y1 = y0 + 1;
            let sy0 = (y0 * sh) / dh;
            let sy1 = (y1 * sh) / dh;

            let src_row0 = &rgba[sy0 * src_stride..(sy0 + 1) * src_stride];
            let src_row1 = &rgba[sy1 * src_stride..(sy1 + 1) * src_stride];

            let y_pair = &mut y_plane[y0 * dw..(y1 + 1) * dw];
            let (y_row0, y_row1) = y_pair.split_at_mut(dw);
            let uv_row = &mut uv_plane[row_pair * dw..(row_pair + 1) * dw];

            for col_pair in 0..(dw / 2) {
                let x0 = col_pair * 2;
                let x1 = x0 + 1;
                let sx0 = ((x0 * sw) / dw) * 4;
                let sx1 = ((x1 * sw) / dw) * 4;

                let (r00, g00, b00) = (
                    src_row0[sx0] as i32,
                    src_row0[sx0 + 1] as i32,
                    src_row0[sx0 + 2] as i32,
                );
                let (r01, g01, b01) = (
                    src_row0[sx1] as i32,
                    src_row0[sx1 + 1] as i32,
                    src_row0[sx1 + 2] as i32,
                );
                let (r10, g10, b10) = (
                    src_row1[sx0] as i32,
                    src_row1[sx0 + 1] as i32,
                    src_row1[sx0 + 2] as i32,
                );
                let (r11, g11, b11) = (
                    src_row1[sx1] as i32,
                    src_row1[sx1 + 1] as i32,
                    src_row1[sx1 + 2] as i32,
                );

                y_row0[x0] = rgb_to_y_bt709(r00, g00, b00);
                y_row0[x1] = rgb_to_y_bt709(r01, g01, b01);
                y_row1[x0] = rgb_to_y_bt709(r10, g10, b10);
                y_row1[x1] = rgb_to_y_bt709(r11, g11, b11);

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                uv_row[x0] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
                uv_row[x1] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
            }
        }
    }
}

/// BT.709 limited-range luma `Y` in `[16, 235]`.
#[inline(always)]
fn rgb_to_y_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

/// BT.709 limited-range blue-difference chroma `U` (`Cb`) in `[16, 240]`.
#[inline(always)]
fn rgb_to_u_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

/// BT.709 limited-range red-difference chroma `V` (`Cr`) in `[16, 240]`.
#[inline(always)]
fn rgb_to_v_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

/// Maps `MfRecorderConfig::quality_level` (`1..=100`, where `85..=95` corresponds to
/// OBS Studio CQP `22..=16` and `88` corresponds to CQP `20`) to a hardware encoder
/// quantization parameter (`QP` in `12..=42`).
#[inline]
pub(crate) fn quality_level_to_qp(quality_level: u32) -> u32 {
    let q = quality_level.clamp(1, 100);
    let qp = 13 + ((100 - q) * 3 + 2) / 5;
    qp.clamp(12, 42)
}

/// Rescales an NV12 frame (`src_w × src_h`) into `dst_w × dst_h` using nearest-neighbor
/// sampling so dynamic canvas resizes never corrupt encoder samples.
///
/// If `src` is too small for `src_w × src_h`, fills `out` with valid BT.709 studio black.
#[cfg(any(windows, test))]
fn rescale_nv12(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out: &mut Vec<u8>,
) {
    let dw = (dst_w.max(2) & !1) as usize;
    let dh = (dst_h.max(2) & !1) as usize;
    let y_size = dw * dh;
    let uv_size = y_size / 2;
    out.resize(y_size + uv_size, 0);
    let (y_dst, uv_dst) = out.split_at_mut(y_size);

    let sw = (src_w & !1) as usize;
    let sh = (src_h & !1) as usize;
    let src_y_size = sw.saturating_mul(sh);
    let src_total = src_y_size.saturating_add(src_y_size / 2);
    if sw < 2 || sh < 2 || src.len() < src_total {
        y_dst.fill(16);
        uv_dst.fill(128);
        return;
    }

    if sw == dw && sh == dh {
        y_dst.copy_from_slice(&src[..y_size]);
        uv_dst.copy_from_slice(&src[y_size..y_size + uv_size]);
        return;
    }

    let (src_y, src_uv) = src[..src_total].split_at(src_y_size);
    for dy in 0..dh {
        let sy = (dy * sh) / dh;
        let s_row = &src_y[sy * sw..(sy + 1) * sw];
        let d_row = &mut y_dst[dy * dw..(dy + 1) * dw];
        for (dx, slot) in d_row.iter_mut().enumerate() {
            *slot = s_row[(dx * sw) / dw];
        }
    }

    let d_uv_h = dh / 2;
    let s_uv_h = sh / 2;
    let d_uv_pairs = dw / 2;
    let s_uv_pairs = sw / 2;
    for dy in 0..d_uv_h {
        let sy = (dy * s_uv_h) / d_uv_h;
        let s_row = &src_uv[sy * sw..(sy + 1) * sw];
        let d_row = &mut uv_dst[dy * dw..(dy + 1) * dw];
        for px in 0..d_uv_pairs {
            let sx = ((px * s_uv_pairs) / d_uv_pairs) * 2;
            let dx = px * 2;
            d_row[dx] = s_row[sx];
            d_row[dx + 1] = s_row[sx + 1];
        }
    }
}

/// Configuration for [`MfMp4Recorder`].
#[derive(Debug, Clone)]
pub struct MfRecorderConfig {
    /// Destination `.mp4` file path.
    pub output_path: PathBuf,
    /// Video frame width in pixels (normalized to an even value `>= 16` for H.264).
    pub width: u32,
    /// Video frame height in pixels (normalized to an even value `>= 16` for H.264).
    pub height: u32,
    /// Numerator of the target video frame rate (e.g. `60` for 60 fps).
    pub fps_num: u32,
    /// Denominator of the target video frame rate (e.g. `1` for 60 fps).
    pub fps_den: u32,
    /// Target average video bitrate in bits per second (e.g. `85_000_000`).
    pub video_bitrate_bps: u32,
    /// Prefer hardware HEVC (`H.265`) encoding when supported (e.g. when OBS profile selects
    /// `obs_nvenc_hevc_tex`), automatically falling back to H.264 if unavailable.
    pub prefer_hevc: bool,
    /// Use constant-quality rate control (`eAVEncCommonRateControlMode_Quality`, matching OBS
    /// CQP/CRF recording quality) instead of fixed average bitrate.
    pub quality_mode: bool,
    /// Target constant-quality level (`1..=100`, where `85..=95` matches OBS CQP `16..=22`).
    pub quality_level: u32,
    /// Optional explicit quantization parameter (`1..=51`, e.g. OBS CQP `20`).
    ///
    /// When set alongside `quality_mode = true`, this exact QP is applied directly to the
    /// hardware encoder (`I = qp - 2`, `P = qp`, matching OBS NVENC CQP) instead of mapping
    /// through `quality_level`.
    pub explicit_qp: Option<u32>,
    /// Encoder quality-vs-speed trade-off (`0..=100`, where `0` is fastest and `100` is highest
    /// quality; `50` matches OBS NVENC HQ default).
    pub quality_vs_speed: u32,
    /// Enable low-latency encoder tuning (`false` matches OBS `hq` recording tuning for maximum
    /// visual quality; `true` matches OBS `ll`/`ull` streaming tuning).
    pub low_latency: bool,
    /// Keyframe interval in seconds (`0` defaults to `2` seconds).
    pub keyint_sec: u32,
    /// Write crash-safe fragmented ISO BMFF (`MFTranscodeContainerType_FMPEG4`) for
    /// Fragmented MP4 / Fragmented MOV containers (falls back to standard MPEG-4 if unsupported).
    pub fragmented: bool,
    /// Audio sample rate in Hz (e.g. `48_000` or `44_100`).
    pub audio_sample_rate: u32,
    /// Number of audio channels (e.g. `2` for stereo).
    pub audio_channels: u16,
    /// Target AAC audio bitrate in bits per second (e.g. `192_000`).
    pub audio_bitrate_bps: u32,
}

impl Default for MfRecorderConfig {
    fn default() -> Self {
        Self {
            output_path: PathBuf::from("recording.mp4"),
            width: 1920,
            height: 1080,
            fps_num: 60,
            fps_den: 1,
            video_bitrate_bps: 35_000_000,
            prefer_hevc: false,
            quality_mode: true,
            quality_level: 88,
            explicit_qp: None,
            quality_vs_speed: 15,
            low_latency: true,
            keyint_sec: 2,
            fragmented: false,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            audio_bitrate_bps: 192_000,
        }
    }
}

impl MfRecorderConfig {
    /// Returns `(width, height)` normalized to even dimensions `>= 16` as
    /// required by H.264 4:2:0 encoders.
    pub fn normalized_dimensions(&self) -> (u32, u32) {
        let w = (self.width.max(16)) & !1;
        let h = (self.height.max(16)) & !1;
        (w, h)
    }

    /// Returns a valid Windows Media Foundation AAC sample rate (`44_100` or `48_000`).
    pub fn normalized_audio_sample_rate(&self) -> u32 {
        if self.audio_sample_rate == 44_100 {
            44_100
        } else {
            48_000
        }
    }

    /// Returns a valid Windows Media Foundation AAC channel count (`1` or `2`).
    pub fn normalized_audio_channels(&self) -> u16 {
        if self.audio_channels <= 1 { 1 } else { 2 }
    }

    /// Returns a Windows Media Foundation AAC `MF_MT_AUDIO_AVG_BYTES_PER_SECOND`
    /// value clamped to the legal set `{12000, 16000, 20000, 24000}`.
    pub fn normalized_aac_bytes_per_sec(&self) -> u32 {
        let target = self.audio_bitrate_bps / 8;
        const VALID: [u32; 4] = [12_000, 16_000, 20_000, 24_000];
        *VALID
            .iter()
            .min_by_key(|&&v| v.abs_diff(target))
            .unwrap_or(&24_000)
    }
}

/// Live telemetry snapshot for [`MfMp4Recorder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MfRecorderStats {
    /// Total number of video frames encoded and written to the sink writer.
    pub frames_encoded: u64,
    /// Total number of video frames dropped because the bounded queue was full.
    pub frames_dropped: u64,
    /// Total number of audio sample frames encoded and written to the sink writer.
    pub audio_samples_encoded: u64,
    /// Current size of the output `.mp4` file in bytes.
    pub bytes_written: u64,
    /// Whether the recorder background worker is currently active.
    pub active: bool,
    /// Whether recording is currently paused.
    pub paused: bool,
    /// Elapsed active recording duration in whole seconds.
    pub elapsed_secs: u64,
}

// ============================================================================
// Windows Media Foundation Implementation
// ============================================================================

#[cfg(windows)]
mod imp {
    use super::*;
    use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, select};
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMaxBitRate,
        CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
        CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
        CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoEncodeFrameTypeQP,
        CODECAPI_AVEncVideoEncodeQP, CODECAPI_AVEncVideoInputColorNominalRange,
        CODECAPI_AVEncVideoInputColorPrimaries, CODECAPI_AVEncVideoInputColorTransferFunction,
        CODECAPI_AVEncVideoInputColorTransferMatrix, CODECAPI_AVEncVideoOutputColorNominalRange,
        CODECAPI_AVEncVideoOutputColorPrimaries, CODECAPI_AVEncVideoOutputColorTransferFunction,
        CODECAPI_AVEncVideoOutputColorTransferMatrix, ICodecAPI, IMFAttributes, IMFMediaBuffer,
        IMFMediaType, IMFSample, IMFSinkWriter, MF_ACCESSMODE_READWRITE, MF_FILEFLAGS_NONE,
        MF_MT_AAC_PAYLOAD_TYPE,
        MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
        MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
        MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
        MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_LEVEL,
        MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
        MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
        MF_OPENMODE_DELETE_IF_EXIST, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
        MF_SINK_WRITER_DISABLE_THROTTLING, MF_SINK_WRITER_STATISTICS, MF_TRANSCODE_CONTAINERTYPE,
        MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateFile,
        MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
        MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_NOSOCKET, MFStartup,
        MFTranscodeContainerType_FMPEG4, MFTranscodeContainerType_MPEG4, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_NV12,
        MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
        MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_PeakConstrainedVBR,
        eAVEncCommonRateControlMode_Quality, eAVEncCommonRateControlMode_UnconstrainedVBR,
        eAVEncH264VLevel5_2, eAVEncH264VProfile_High, eAVEncVideoColorNominalRange_16_235,
        eAVEncVideoColorPrimaries_BT709, eAVEncVideoColorTransferFunction_22_709,
        eAVEncVideoColorTransferMatrix_BT709,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{GUID, HSTRING, Interface, PCWSTR};

    /// Bounded video queue capacity (96 × 3.1 MB NV12 recycled buffers ≈ 400 ms at 240 FPS, absorbing
    /// heavy 3D game GPU bursts at 240/360 FPS with zero per-frame OS heap allocations).
    const VIDEO_QUEUE_CAPACITY: usize = 96;
    /// Bounded pool of recycled NV12 buffers returned from the encoder thread to the compositor.
    const NV12_RECYCLE_CAPACITY: usize = 48;
    /// Bounded audio queue capacity.
    const AUDIO_QUEUE_CAPACITY: usize = 128;
    /// Startup handshake timeout for the background MF thread (generous to handle laptop
    /// dGPU wake-up and hardware MFT enumeration during `SetInputMediaType`).
    const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);

    enum VideoFramePayload {
        Rgba(Vec<u8>),
        Nv12(Vec<u8>),
    }

    struct VideoFrameMsg {
        payload: VideoFramePayload,
        width: u32,
        height: u32,
        timestamp_hns: i64,
        duration_hns: i64,
    }

    struct AudioChunkMsg {
        pcm_i16: Vec<i16>,
        frames: usize,
        timestamp_hns: i64,
        duration_hns: i64,
    }

    struct SharedState {
        frames_encoded: AtomicU64,
        frames_dropped: AtomicU64,
        audio_samples_encoded: AtomicU64,
        bytes_written: AtomicU64,
        active: AtomicBool,
        paused: AtomicBool,
        /// Accumulated paused milliseconds prior to any ongoing pause.
        paused_accum_ms: AtomicU64,
        /// Milliseconds since `started_at` when the current pause began (`u64::MAX` if not paused).
        pause_started_ms: AtomicU64,
        started_at: Instant,
    }

    impl SharedState {
        fn new() -> Self {
            Self {
                frames_encoded: AtomicU64::new(0),
                frames_dropped: AtomicU64::new(0),
                audio_samples_encoded: AtomicU64::new(0),
                bytes_written: AtomicU64::new(0),
                active: AtomicBool::new(true),
                paused: AtomicBool::new(false),
                paused_accum_ms: AtomicU64::new(0),
                pause_started_ms: AtomicU64::new(u64::MAX),
                started_at: Instant::now(),
            }
        }

        fn elapsed_active_secs(&self) -> u64 {
            let total_ms = self.started_at.elapsed().as_millis() as u64;
            let mut paused_ms = self.paused_accum_ms.load(Ordering::Relaxed);
            let pause_start = self.pause_started_ms.load(Ordering::Relaxed);
            if pause_start != u64::MAX && total_ms >= pause_start {
                paused_ms = paused_ms.saturating_add(total_ms - pause_start);
            }
            total_ms.saturating_sub(paused_ms) / 1000
        }

        fn set_paused(&self, paused: bool) {
            let was_paused = self.paused.swap(paused, Ordering::AcqRel);
            if paused && !was_paused {
                let now_ms = self.started_at.elapsed().as_millis() as u64;
                self.pause_started_ms.store(now_ms, Ordering::Release);
            } else if !paused && was_paused {
                let start_ms = self.pause_started_ms.swap(u64::MAX, Ordering::AcqRel);
                if start_ms != u64::MAX {
                    let now_ms = self.started_at.elapsed().as_millis() as u64;
                    let delta = now_ms.saturating_sub(start_ms);
                    self.paused_accum_ms.fetch_add(delta, Ordering::Relaxed);
                }
            }
        }
    }

    /// Hardware-accelerated Windows Media Foundation MP4 recorder (`H.264` + `AAC`).
    ///
    /// Runs all color conversion, COM/Media Foundation calls, hardware/software
    /// encoding, and MP4 muxing on a dedicated background thread so calling
    /// threads (such as a 60 fps UI or render loop) never block.
    pub struct MfMp4Recorder {
        output_path: PathBuf,
        audio_sample_rate: u32,
        audio_channels: u16,
        actual_fps: u32,
        video_tx: Option<Sender<VideoFrameMsg>>,
        audio_tx: Option<Sender<AudioChunkMsg>>,
        recycle_rx: Receiver<Vec<u8>>,
        recycle_tx: Sender<Vec<u8>>,
        worker: Option<JoinHandle<Result<(), String>>>,
        shared: Arc<SharedState>,
    }

    impl MfMp4Recorder {
        /// Starts a new Media Foundation MP4 recording session on a dedicated
        /// background thread (`"robs-mf-recorder"`).
        ///
        /// Waits synchronously (up to 5 seconds) for Media Foundation
        /// initialization and `IMFSinkWriter::BeginWriting()` confirmation
        /// before returning `Ok(Self)`.
        pub fn start(cfg: MfRecorderConfig) -> Result<Self, String> {
            if let Some(parent) = cfg.output_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "failed to create output directory '{}': {e}",
                        parent.display()
                    )
                })?;
            }

            let output_path = cfg.output_path.clone();
            let audio_sample_rate = cfg.normalized_audio_sample_rate();
            let audio_channels = cfg.normalized_audio_channels();

            let (video_tx, video_rx) = bounded::<VideoFrameMsg>(VIDEO_QUEUE_CAPACITY);
            let (audio_tx, audio_rx) = bounded::<AudioChunkMsg>(AUDIO_QUEUE_CAPACITY);
            let (recycle_tx, recycle_rx) = bounded::<Vec<u8>>(NV12_RECYCLE_CAPACITY);
            let (init_tx, init_rx) = bounded::<Result<u32, String>>(1);

            let shared = Arc::new(SharedState::new());
            let worker_shared = Arc::clone(&shared);
            let worker_recycle_tx = recycle_tx.clone();

            let worker = std::thread::Builder::new()
                .name("robs-mf-recorder".to_string())
                .spawn(move || {
                    run_encoder_thread(
                        cfg,
                        video_rx,
                        audio_rx,
                        worker_recycle_tx,
                        init_tx,
                        worker_shared,
                    )
                })
                .map_err(|e| format!("failed to spawn Media Foundation recorder thread: {e}"))?;

            match init_rx.recv_timeout(STARTUP_TIMEOUT) {
                Ok(Ok(actual_fps)) => Ok(Self {
                    output_path,
                    audio_sample_rate,
                    audio_channels,
                    actual_fps,
                    video_tx: Some(video_tx),
                    audio_tx: Some(audio_tx),
                    recycle_rx,
                    recycle_tx,
                    worker: Some(worker),
                    shared,
                }),
                Ok(Err(err)) => {
                    shared.active.store(false, Ordering::Release);
                    drop(video_tx);
                    drop(audio_tx);
                    let _ = worker.join();
                    Err(err)
                }
                Err(e) => {
                    shared.active.store(false, Ordering::Release);
                    drop(video_tx);
                    drop(audio_tx);
                    let _ = worker.join();
                    Err(format!(
                        "Media Foundation recorder startup timed out or failed: {e}"
                    ))
                }
            }
        }

        /// Attempts to enqueue a tightly packed 8-bit `RGBA` video frame
        /// without blocking the caller. Returns `true` if accepted by the encoder queue.
        ///
        /// If the recorder is paused or stopped, the frame is ignored. If the
        /// bounded video queue is full, the frame is dropped, `false` is returned, and
        /// [`MfRecorderStats::frames_dropped`] is incremented.
        pub fn try_push_video_rgba(
            &self,
            rgba: Vec<u8>,
            width: u32,
            height: u32,
            timestamp_hns: i64,
            duration_hns: i64,
        ) -> bool {
            self.enqueue_video_msg(
                VideoFramePayload::Rgba(rgba),
                width,
                height,
                timestamp_hns,
                duration_hns,
            )
        }

        /// Attempts to enqueue a pre-converted BT.709 limited-range `NV12` video frame
        /// (`width * height * 3 / 2` bytes) without blocking the caller. Returns `true`
        /// if accepted by the encoder queue.
        ///
        /// When `(width, height)` matches the recorder's configured output dimensions,
        /// the buffer is written directly to the Media Foundation encoder with zero CPU
        /// color conversion overhead.
        ///
        /// If the recorder is paused or stopped, the frame is ignored. If the bounded
        /// video queue is full, the frame is dropped, `false` is returned, and
        /// [`MfRecorderStats::frames_dropped`] is incremented.
        pub fn try_push_video_nv12(
            &self,
            nv12: Vec<u8>,
            width: u32,
            height: u32,
            timestamp_hns: i64,
            duration_hns: i64,
        ) -> bool {
            self.enqueue_video_msg(
                VideoFramePayload::Nv12(nv12),
                width,
                height,
                timestamp_hns,
                duration_hns,
            )
        }

        fn enqueue_video_msg(
            &self,
            payload: VideoFramePayload,
            width: u32,
            height: u32,
            timestamp_hns: i64,
            duration_hns: i64,
        ) -> bool {
            if self.shared.paused.load(Ordering::Acquire)
                || !self.shared.active.load(Ordering::Acquire)
            {
                if let VideoFramePayload::Nv12(buf) = payload {
                    let _ = self.recycle_tx.try_send(buf);
                }
                return false;
            }
            let Some(tx) = &self.video_tx else {
                if let VideoFramePayload::Nv12(buf) = payload {
                    let _ = self.recycle_tx.try_send(buf);
                }
                return false;
            };
            let msg = VideoFrameMsg {
                payload,
                width,
                height,
                timestamp_hns: timestamp_hns.max(0),
                duration_hns: duration_hns.max(1),
            };
            match tx.try_send(msg) {
                Ok(()) => true,
                Err(TrySendError::Full(dropped)) => {
                    if let VideoFramePayload::Nv12(buf) = dropped.payload {
                        let _ = self.recycle_tx.try_send(buf);
                    }
                    self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
                    false
                }
                Err(TrySendError::Disconnected(dropped)) => {
                    if let VideoFramePayload::Nv12(buf) = dropped.payload {
                        let _ = self.recycle_tx.try_send(buf);
                    }
                    self.shared.active.store(false, Ordering::Release);
                    false
                }
            }
        }

        /// Drains completed NV12 frame buffers returned by the encoder thread into `out`
        /// so the GPU readback ring can reuse them with zero per-frame OS heap allocations.
        pub fn drain_recycled_buffers(&self, out: &mut Vec<Vec<u8>>) {
            while let Ok(buf) = self.recycle_rx.try_recv() {
                if out.len() < NV12_RECYCLE_CAPACITY {
                    out.push(buf);
                }
            }
        }

        /// Interleaves planar `f32` audio samples (`[-1.0, 1.0]`) into 16-bit
        /// signed PCM and attempts to enqueue them without blocking.
        ///
        /// If the recorder is paused or stopped, or `frames == 0`, the chunk is
        /// ignored.
        pub fn try_push_audio_planar(&self, planes: &[Vec<f32>], frames: usize, timestamp_hns: i64) {
            if frames == 0
                || planes.is_empty()
                || self.shared.paused.load(Ordering::Acquire)
                || !self.shared.active.load(Ordering::Acquire)
            {
                return;
            }
            let Some(tx) = &self.audio_tx else {
                return;
            };

            let channels = self.audio_channels as usize;
            let mut pcm_i16 = Vec::with_capacity(frames * channels);

            if channels == 1 {
                let ch0 = &planes[0];
                let count = frames.min(ch0.len());
                for &s in &ch0[..count] {
                    pcm_i16.push(f32_to_i16(s));
                }
                for _ in count..frames {
                    pcm_i16.push(0);
                }
            } else {
                let left = &planes[0];
                let right = if planes.len() >= 2 {
                    &planes[1]
                } else {
                    &planes[0]
                };
                for i in 0..frames {
                    let l = left.get(i).copied().unwrap_or(0.0);
                    let r = right.get(i).copied().unwrap_or(0.0);
                    pcm_i16.push(f32_to_i16(l));
                    pcm_i16.push(f32_to_i16(r));
                }
            }

            let duration_hns =
                ((frames as i64) * 10_000_000 / (self.audio_sample_rate as i64)).max(1);

            let msg = AudioChunkMsg {
                pcm_i16,
                frames,
                timestamp_hns: timestamp_hns.max(0),
                duration_hns,
            };

            if let Err(TrySendError::Disconnected(_)) = tx.try_send(msg) {
                self.shared.active.store(false, Ordering::Release);
            }
        }

        /// Returns the active encoded video frame rate negotiated with the MFT.
        #[must_use]
        pub fn actual_fps(&self) -> u32 {
            self.actual_fps
        }

        /// Pauses or resumes recording.
        pub fn set_paused(&self, paused: bool) {
            self.shared.set_paused(paused);
        }

        /// Returns `true` if recording is currently paused.
        pub fn is_paused(&self) -> bool {
            self.shared.paused.load(Ordering::Acquire)
        }

        /// Returns a snapshot of live recording statistics.
        pub fn stats(&self) -> MfRecorderStats {
            MfRecorderStats {
                frames_encoded: self.shared.frames_encoded.load(Ordering::Relaxed),
                frames_dropped: self.shared.frames_dropped.load(Ordering::Relaxed),
                audio_samples_encoded: self.shared.audio_samples_encoded.load(Ordering::Relaxed),
                bytes_written: self.shared.bytes_written.load(Ordering::Relaxed),
                active: self.shared.active.load(Ordering::Acquire),
                paused: self.shared.paused.load(Ordering::Acquire),
                elapsed_secs: self.shared.elapsed_active_secs(),
            }
        }

        /// Stops recording, finalizes the MP4 container (`moov` atom), releases
        /// Media Foundation encoder resources on the worker thread, verifies the
        /// output file exists and is non-empty, and returns the recorded file path.
        pub fn stop(mut self) -> Result<PathBuf, String> {
            self.finish_internal()
        }

        fn finish_internal(&mut self) -> Result<PathBuf, String> {
            // Closing both senders signals the worker thread to drain and finalize.
            self.video_tx.take();
            self.audio_tx.take();

            let worker_result = if let Some(handle) = self.worker.take() {
                match handle.join() {
                    Ok(res) => res,
                    Err(_) => Err("Media Foundation recorder thread panicked".to_string()),
                }
            } else {
                Ok(())
            };

            self.shared.active.store(false, Ordering::Release);
            worker_result?;

            let meta = std::fs::metadata(&self.output_path).map_err(|e| {
                format!(
                    "finalized MP4 file '{}' is missing or unreadable: {e}",
                    self.output_path.display()
                )
            })?;
            if meta.len() == 0 {
                return Err(format!(
                    "finalized MP4 file '{}' is empty (0 bytes)",
                    self.output_path.display()
                ));
            }
            self.shared.bytes_written.store(meta.len(), Ordering::Relaxed);
            Ok(self.output_path.clone())
        }
    }

    impl Drop for MfMp4Recorder {
        fn drop(&mut self) {
            if self.worker.is_some() {
                let _ = self.finish_internal();
            }
        }
    }

    #[inline(always)]
    fn f32_to_i16(sample: f32) -> i16 {
        let clamped = sample.clamp(-1.0, 1.0);
        (clamped * 32767.0).round() as i16
    }

    #[inline(always)]
    fn pack_u64(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> Result<Self, String> {
            // SAFETY: Standard per-thread COM initialization for MTA.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Ok(Self {
                    should_uninit: true,
                })
            } else {
                // RPC_E_CHANGED_MODE (0x80010106) means COM is already initialized on this thread.
                const RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;
                if hr.0 == RPC_E_CHANGED_MODE {
                    Ok(Self {
                        should_uninit: false,
                    })
                } else {
                    Err(format!("CoInitializeEx failed: {hr:?}"))
                }
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Paired with successful `CoInitializeEx` on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Ensures Windows Media Foundation is initialized once per process.
    ///
    /// Rapidly cycling `MFStartup`/`MFShutdown` across back-to-back recording sessions
    /// can stall `mfplat.dll` work-queue teardown and hardware NVENC MFT initialization,
    /// so we initialize Media Foundation once for the lifetime of the process (matching
    /// Microsoft / Chromium / OBS best practices).
    fn ensure_mf_started() -> Result<(), String> {
        static MF_INIT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        MF_INIT
            .get_or_init(|| {
                // SAFETY: `MFStartup` is called once per process with `MF_VERSION`.
                unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                    .map_err(|e| format!("MFStartup failed: {e}"))
            })
            .clone()
    }

    struct ConfiguredSinkWriter {
        writer: IMFSinkWriter,
        video_stream_index: u32,
        audio_stream_index: Option<u32>,
        hardware_enabled: bool,
        codec_name: &'static str,
        negotiated_fps: u32,
    }

    fn create_sink_writer_with_mode(
        cfg: &MfRecorderConfig,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        use_hevc: bool,
        enable_hardware: bool,
    ) -> Result<ConfiguredSinkWriter, String> {
        let mut attrs_opt: Option<IMFAttributes> = None;
        // SAFETY: Valid out-pointer and attribute count.
        unsafe { MFCreateAttributes(&mut attrs_opt, 4) }
            .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
        let attrs = attrs_opt.ok_or_else(|| "MFCreateAttributes returned null".to_string())?;

        let container_guid = if cfg.fragmented {
            &MFTranscodeContainerType_FMPEG4
        } else {
            &MFTranscodeContainerType_MPEG4
        };

        // SAFETY: All attribute keys match their documented value types.
        // Disable Media Foundation's coarse ~16ms internal throttling (which otherwise caps
        // high-FPS recordings to ~147 FPS) and enforce shallow-queue backpressure via
        // `IMFSinkWriter::GetStatistics` inside `run_encoder_thread` so we sustain full
        // 240-360 FPS with zero RAM bloat and fast non-blocking `Finalize()`.
        unsafe {
            attrs
                .SetUINT32(
                    &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                    u32::from(enable_hardware),
                )
                .map_err(|e| format!("failed to set MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS: {e}"))?;
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
                .map_err(|e| format!("failed to set MF_SINK_WRITER_DISABLE_THROTTLING: {e}"))?;
            attrs
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, container_guid)
                .map_err(|e| format!("failed to set MF_TRANSCODE_CONTAINERTYPE: {e}"))?;
        }

        let path_w = HSTRING::from(cfg.output_path.as_os_str());
        let is_mp4_ext = cfg
            .output_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));

        // For non-`.mp4` extensions such as `.mov` (Hybrid MOV / Fragmented MOV), open an
        // explicit `IMFByteStream` via `MFCreateFile` so Media Foundation uses our explicit
        // `MF_TRANSCODE_CONTAINERTYPE` GUID instead of rejecting the `.mov` URL suffix.
        let open_writer = |use_attrs: &IMFAttributes| -> Result<IMFSinkWriter, String> {
            if is_mp4_ext {
                // SAFETY: `path_w` is null-terminated UTF-16 and `use_attrs` is valid.
                unsafe {
                    MFCreateSinkWriterFromURL(PCWSTR(path_w.as_ptr()), None, Some(use_attrs))
                }
                .map_err(|e| {
                    format!(
                        "MFCreateSinkWriterFromURL('{}') failed: {e}",
                        cfg.output_path.display()
                    )
                })
            } else {
                // SAFETY: `path_w` is null-terminated UTF-16.
                let byte_stream = unsafe {
                    MFCreateFile(
                        MF_ACCESSMODE_READWRITE,
                        MF_OPENMODE_DELETE_IF_EXIST,
                        MF_FILEFLAGS_NONE,
                        PCWSTR(path_w.as_ptr()),
                    )
                }
                .map_err(|e| {
                    format!(
                        "MFCreateFile('{}') failed: {e}",
                        cfg.output_path.display()
                    )
                })?;
                // SAFETY: `byte_stream` and `use_attrs` are valid COM pointers.
                unsafe {
                    MFCreateSinkWriterFromURL(PCWSTR::null(), Some(&byte_stream), Some(use_attrs))
                }
                .map_err(|e| {
                    format!(
                        "MFCreateSinkWriterFromURL(bytestream '{}') failed: {e}",
                        cfg.output_path.display()
                    )
                })
            }
        };

        let writer = match open_writer(&attrs) {
            Ok(w) => w,
            Err(first_err) if cfg.fragmented => {
                // Fallback to standard MPEG-4 container if FMPEG4 sink is unavailable on older Windows.
                tracing::debug!(
                    error = %first_err,
                    "MFTranscodeContainerType_FMPEG4 unavailable; falling back to MPEG4 container"
                );
                unsafe {
                    attrs
                        .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                        .map_err(|e| format!("failed to set fallback MPEG4 container: {e}"))?;
                }
                open_writer(&attrs)?
            }
            Err(err) => return Err(err),
        };

        let eff_fps = ((f64::from(fps_num) / f64::from(fps_den.max(1))).round() as u32).max(1);
        let keyint_sec = if cfg.keyint_sec == 0 { 2 } else { cfg.keyint_sec.min(10) };
        let gop_frames = eff_fps.saturating_mul(keyint_sec).max(eff_fps);

        // In quality (CQP) mode, advertise a generous bitrate budget on the output media type
        // so MFTs that derive their VBV / peak bitrate ceiling from `MF_MT_AVG_BITRATE` do not
        // throttle high-motion gameplay to low bitrates.
        let base_bitrate = cfg.video_bitrate_bps.clamp(1_000_000, 150_000_000);
        let bitrate_bps = if cfg.quality_mode {
            base_bitrate.max(80_000_000).min(150_000_000)
        } else {
            base_bitrate
        };
        let codec_name = if use_hevc { "HEVC" } else { "H.264" };

        // Configure HEVC or H.264 output video stream with full BT.709 color metadata.
        let video_out = create_video_output_type(
            width,
            height,
            fps_num,
            fps_den,
            bitrate_bps,
            gop_frames,
            use_hevc,
            true,
        )?;
        // SAFETY: `video_out` is a valid `IMFMediaType`.
        let video_stream_index = unsafe { writer.AddStream(&video_out) }
            .or_else(|_| {
                // Retry without explicit High profile / Level 5.2 if a constrained MFT rejects it.
                let fallback_out = create_video_output_type(
                    width,
                    height,
                    fps_num,
                    fps_den,
                    bitrate_bps,
                    gop_frames,
                    use_hevc,
                    false,
                )?;
                unsafe { writer.AddStream(&fallback_out) }
                    .map_err(|e| format!("AddStream({codec_name}) failed: {e}"))
            })?;

        // Configure NV12 input video type (BT.709 limited range) + initial `pEncodingParameters`.
        // NVIDIA NVENC MFTs call `nvEncInitializeEncoder()` during `SetInputMediaType`, so
        // `CODECAPI_AVEncCommonRateControlMode = Quality` and explicit QP MUST be passed in
        // `pEncodingParameters` here for true hardware CQP (not just VBR!).
        let video_in = create_nv12_input_type(width, height, fps_num, fps_den)?;
        let enc_params = build_encoder_tuning_attributes(cfg, bitrate_bps, gop_frames).ok();
        // SAFETY: `video_in` is a valid `IMFMediaType` for `video_stream_index`.
        let set_input_res = unsafe {
            if let Some(ref params) = enc_params {
                writer
                    .SetInputMediaType(video_stream_index, &video_in, Some(params))
                    .or_else(|e| {
                        tracing::debug!(
                            codec = codec_name,
                            error = %e,
                            "SetInputMediaType with encoding params rejected; retrying without params and configuring via ICodecAPI"
                        );
                        writer.SetInputMediaType(video_stream_index, &video_in, None)
                    })
            } else {
                writer.SetInputMediaType(video_stream_index, &video_in, None)
            }
        };
        set_input_res.map_err(|e| format!("SetInputMediaType(NV12/{codec_name}) failed: {e}"))?;

        // Also configure the encoder MFT directly via `ICodecAPI` BEFORE `BeginWriting()` so
        // MFTs that ignore `pEncodingParameters` (or need dynamic `InputColor*` BT.709 VUI /
        // `QualityVsSpeed` / QP tuning) still apply exact OBS-equivalent quality and colorimetry.
        configure_encoder_codec_api(&writer, video_stream_index, cfg, bitrate_bps, gop_frames, codec_name);

        // Configure optional AAC audio stream (logs warning and continues video-only on failure).
        let audio_stream_index = match try_add_audio_stream(&writer, cfg) {
            Ok(idx) => Some(idx),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Media Foundation AAC audio stream setup failed; continuing video-only"
                );
                None
            }
        };

        // SAFETY: All streams and input media types are configured.
        unsafe { writer.BeginWriting() }.map_err(|e| format!("BeginWriting({codec_name}) failed: {e}"))?;

        let negotiated_fps = eff_fps;
        Ok(ConfiguredSinkWriter {
            writer,
            video_stream_index,
            audio_stream_index,
            hardware_enabled: enable_hardware,
            codec_name,
            negotiated_fps,
        })
    }

    fn build_encoder_tuning_attributes(
        cfg: &MfRecorderConfig,
        bitrate_bps: u32,
        gop_frames: u32,
    ) -> Result<IMFAttributes, String> {
        let mut attrs_opt: Option<IMFAttributes> = None;
        // SAFETY: Valid out-pointer and initial capacity.
        unsafe { MFCreateAttributes(&mut attrs_opt, 8) }
            .map_err(|e| format!("MFCreateAttributes(enc) failed: {e}"))?;
        let attrs = attrs_opt.ok_or_else(|| "MFCreateAttributes(enc) returned null".to_string())?;

        // SAFETY: All CODECAPI keys use documented UINT32/UINT64 values per Media Foundation docs.
        // Note: In Quality/CQP mode we intentionally do NOT set `CODECAPI_AVEncCommonMeanBitRate`,
        // because hardware MFTs (including NVIDIA NVENC) may clamp or override CQP when a mean
        // bitrate attribute is present alongside `eAVEncCommonRateControlMode_Quality`.
        unsafe {
            if cfg.quality_mode {
                let qp = cfg
                    .explicit_qp
                    .map(|q| q.clamp(1, 51))
                    .unwrap_or_else(|| quality_level_to_qp(cfg.quality_level));
                let i_qp = qp.saturating_sub(2).max(1);
                let b_qp = qp.saturating_add(2).min(51);
                let frame_type_qp =
                    (u64::from(b_qp) << 32) | (u64::from(qp) << 16) | u64::from(i_qp);
                let _ = attrs.SetUINT32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_Quality.0 as u32,
                );
                let _ = attrs.SetUINT32(
                    &CODECAPI_AVEncCommonQuality,
                    cfg.quality_level.clamp(60, 100),
                );
                let _ = attrs.SetUINT64(&CODECAPI_AVEncVideoEncodeQP, u64::from(qp));
                let _ = attrs.SetUINT64(&CODECAPI_AVEncVideoEncodeFrameTypeQP, frame_type_qp);
            } else {
                let _ = attrs.SetUINT32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
                );
                let _ = attrs.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, bitrate_bps);
                let _ = attrs.SetUINT32(
                    &CODECAPI_AVEncCommonMaxBitRate,
                    bitrate_bps.saturating_mul(3) / 2,
                );
            }
            let _ = attrs.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop_frames);
            let _ = attrs.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        }
        Ok(attrs)
    }

    /// Queries `ICodecAPI` directly from the sink writer's video encoder MFT and applies
    /// OBS-equivalent CQP / high-bitrate VBR rate control, BT.709 color signaling, GOP size,
    /// and B-frame count.
    fn configure_encoder_codec_api(
        writer: &IMFSinkWriter,
        video_stream_index: u32,
        cfg: &MfRecorderConfig,
        bitrate_bps: u32,
        gop_frames: u32,
        codec_name: &'static str,
    ) {
        let mut raw_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `GetServiceForStream` with `GUID::zeroed()` and `ICodecAPI::IID` writes an
        // `AddRef`'d `ICodecAPI` interface pointer on success.
        let service_res = unsafe {
            writer.GetServiceForStream(
                video_stream_index,
                &GUID::zeroed(),
                &ICodecAPI::IID,
                &mut raw_ptr,
            )
        };
        if service_res.is_err() || raw_ptr.is_null() {
            tracing::debug!(
                codec = codec_name,
                error = ?service_res.err(),
                "ICodecAPI not exposed by sink writer stream; relying on media type attributes"
            );
            return;
        }
        // SAFETY: `raw_ptr` is a non-null `AddRef`'d `ICodecAPI` pointer returned by COM.
        let codec_api = unsafe { ICodecAPI::from_raw(raw_ptr) };

        let set_u32 = |guid: &GUID, val: u32| -> windows::core::Result<()> {
            let v = VARIANT::from(val);
            // SAFETY: `guid` and `v` are valid pointers for the duration of `SetValue`.
            unsafe { codec_api.SetValue(guid, &v) }
        };
        let set_u64 = |guid: &GUID, val: u64| -> windows::core::Result<()> {
            let v = VARIANT::from(val);
            // SAFETY: `guid` and `v` are valid pointers for the duration of `SetValue`.
            unsafe { codec_api.SetValue(guid, &v) }
        };
        let set_bool = |guid: &GUID, val: bool| -> windows::core::Result<()> {
            let v = VARIANT::from(val);
            // SAFETY: `guid` and `v` are valid pointers for the duration of `SetValue`.
            unsafe { codec_api.SetValue(guid, &v) }
        };

        let gop_res = set_u32(&CODECAPI_AVEncMPVGOPSize, gop_frames);
        let bframe_res = set_u32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        let rt_res = set_bool(&CODECAPI_AVEncCommonRealTime, true);
        // Disable LowLatency by default (`cfg.low_latency = false`) so NVIDIA NVENC uses
        // High Quality (`hq`) tuning matching OBS Studio local recordings instead of degraded
        // low-latency mode.
        let ll_res = set_bool(&CODECAPI_AVEncCommonLowLatency, cfg.low_latency);
        let qvs_val = cfg.quality_vs_speed.clamp(0, 100);
        let qvs_res = set_u32(&CODECAPI_AVEncCommonQualityVsSpeed, qvs_val);

        // Explicitly tag BT.709 limited-range color metadata via ICodecAPI so hardware MFTs emit
        // complete VUI colorimetry headers (`color_space=bt709`, `color_range=tv`, etc.).
        let in_range_res = set_u32(
            &CODECAPI_AVEncVideoInputColorNominalRange,
            eAVEncVideoColorNominalRange_16_235.0 as u32,
        );
        let in_prim_res = set_u32(
            &CODECAPI_AVEncVideoInputColorPrimaries,
            eAVEncVideoColorPrimaries_BT709.0 as u32,
        );
        let in_trc_res = set_u32(
            &CODECAPI_AVEncVideoInputColorTransferFunction,
            eAVEncVideoColorTransferFunction_22_709.0 as u32,
        );
        let in_mat_res = set_u32(
            &CODECAPI_AVEncVideoInputColorTransferMatrix,
            eAVEncVideoColorTransferMatrix_BT709.0 as u32,
        );
        let out_range_res = set_u32(
            &CODECAPI_AVEncVideoOutputColorNominalRange,
            eAVEncVideoColorNominalRange_16_235.0 as u32,
        );
        let out_prim_res = set_u32(
            &CODECAPI_AVEncVideoOutputColorPrimaries,
            eAVEncVideoColorPrimaries_BT709.0 as u32,
        );
        let out_trc_res = set_u32(
            &CODECAPI_AVEncVideoOutputColorTransferFunction,
            eAVEncVideoColorTransferFunction_22_709.0 as u32,
        );
        let out_mat_res = set_u32(
            &CODECAPI_AVEncVideoOutputColorTransferMatrix,
            eAVEncVideoColorTransferMatrix_BT709.0 as u32,
        );
        let _ = (in_range_res, in_prim_res, in_trc_res, in_mat_res);

        if cfg.quality_mode {
            let qp = cfg
                .explicit_qp
                .map(|q| q.clamp(1, 51))
                .unwrap_or_else(|| quality_level_to_qp(cfg.quality_level));
            // Per Microsoft Media Foundation `codecapi.h` + verified on NVIDIA RTX 3070 MFT:
            // - `CODECAPI_AVEncVideoEncodeQP` defaults to `0x1a` (scalar QP 26).
            // - `CODECAPI_AVEncVideoEncodeFrameTypeQP` uses packed `(B << 32) | (P << 16) | I`
            //   (each 16-bit field in `0..=51`). Match OBS NVENC CQP: sharper I-frame (`qp - 2`)
            //   and exact P-frame `qp`.
            let i_qp = qp.saturating_sub(2).max(1);
            let b_qp = qp.saturating_add(2).min(51);
            let frame_type_qp =
                (u64::from(b_qp) << 32) | (u64::from(qp) << 16) | u64::from(i_qp);

            // 1. Enable Constant Quality (CQP) rate control and set explicit per-frame-type QP
            // (falling back to scalar `EncodeQP` only if `FrameTypeQP` is unsupported).
            let rc_quality_res = set_u32(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_Quality.0 as u32,
            );
            let quality_res = set_u32(
                &CODECAPI_AVEncCommonQuality,
                cfg.quality_level.clamp(60, 100),
            );
            let qp_res = set_u64(&CODECAPI_AVEncVideoEncodeQP, u64::from(qp));
            let ft_qp_res = set_u64(&CODECAPI_AVEncVideoEncodeFrameTypeQP, frame_type_qp);

            // If the MFT does not support `Quality` mode or `EncodeQP`, fall back to high-bitrate
            // VBR so we still deliver razor-sharp 50-85+ Mbps gameplay instead of an 8 Mbps default.
            if rc_quality_res.is_err() && qp_res.is_err() && ft_qp_res.is_err() {
                let _ = set_u32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
                )
                .or_else(|_| {
                    set_u32(
                        &CODECAPI_AVEncCommonRateControlMode,
                        eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
                    )
                });
                let _ = set_u32(&CODECAPI_AVEncCommonMeanBitRate, bitrate_bps);
                let _ = set_u32(
                    &CODECAPI_AVEncCommonMaxBitRate,
                    bitrate_bps.saturating_mul(3) / 2,
                );
            }

            tracing::info!(
                codec = codec_name,
                qp,
                quality_level = cfg.quality_level,
                rc_quality_ok = rc_quality_res.is_ok(),
                quality_ok = quality_res.is_ok(),
                qp_ok = qp_res.is_ok(),
                ft_qp_ok = ft_qp_res.is_ok(),
                gop_ok = gop_res.is_ok(),
                bframe_ok = bframe_res.is_ok(),
                rt_ok = rt_res.is_ok(),
                ll_ok = ll_res.is_ok(),
                qvs_ok = qvs_res.is_ok(),
                color_vui_ok = out_prim_res.is_ok() && out_mat_res.is_ok() && out_trc_res.is_ok() && out_range_res.is_ok(),
                "Configured MF encoder via ICodecAPI (quality/CQP mode)"
            );
        } else {
            let rc_vbr_res = set_u32(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
            )
            .or_else(|_| {
                set_u32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
                )
            });
            let mean_res = set_u32(&CODECAPI_AVEncCommonMeanBitRate, bitrate_bps);
            let max_res = set_u32(
                &CODECAPI_AVEncCommonMaxBitRate,
                bitrate_bps.saturating_mul(3) / 2,
            );
            tracing::info!(
                codec = codec_name,
                bitrate_bps,
                rc_vbr_ok = rc_vbr_res.is_ok(),
                mean_ok = mean_res.is_ok(),
                max_ok = max_res.is_ok(),
                gop_ok = gop_res.is_ok(),
                bframe_ok = bframe_res.is_ok(),
                rt_ok = rt_res.is_ok(),
                ll_ok = ll_res.is_ok(),
                qvs_ok = qvs_res.is_ok(),
                "Configured MF encoder via ICodecAPI (VBR mode)"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_video_output_type(
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        bitrate_bps: u32,
        gop_frames: u32,
        use_hevc: bool,
        set_profile_and_level: bool,
    ) -> Result<IMFMediaType, String> {
        // SAFETY: Standard Media Foundation factory call.
        let mt = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("MFCreateMediaType(video out) failed: {e}"))?;
        // SAFETY: All attribute keys match their documented MF value types.
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("SetGUID(MF_MT_MAJOR_TYPE) failed: {e}"))?;
            mt.SetGUID(
                &MF_MT_SUBTYPE,
                if use_hevc {
                    &MFVideoFormat_HEVC
                } else {
                    &MFVideoFormat_H264
                },
            )
            .map_err(|e| format!("SetGUID(video subtype) failed: {e}"))?;
            mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
                .map_err(|e| format!("SetUINT32(MF_MT_AVG_BITRATE) failed: {e}"))?;
            mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| format!("SetUINT32(MF_MT_INTERLACE_MODE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
                .map_err(|e| format!("SetUINT64(MF_MT_FRAME_SIZE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den))
                .map_err(|e| format!("SetUINT64(MF_MT_FRAME_RATE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("SetUINT64(MF_MT_PIXEL_ASPECT_RATIO) failed: {e}"))?;
            let _ = mt.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, gop_frames);
            // Tag BT.709 limited-range color metadata into MP4/VUI so VLC & editors decode exact colors.
            let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            if set_profile_and_level && !use_hevc {
                let _ = mt.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
                if fps_num > 60 {
                    let _ = mt.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel5_2.0 as u32);
                }
            }
        }
        Ok(mt)
    }

    fn create_nv12_input_type(
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> Result<IMFMediaType, String> {
        // SAFETY: Standard Media Foundation factory call.
        let mt = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("MFCreateMediaType(video in) failed: {e}"))?;
        // SAFETY: All attribute keys match their documented MF value types.
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("SetGUID(MF_MT_MAJOR_TYPE) failed: {e}"))?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| format!("SetGUID(MFVideoFormat_NV12) failed: {e}"))?;
            mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| format!("SetUINT32(MF_MT_INTERLACE_MODE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
                .map_err(|e| format!("SetUINT64(MF_MT_FRAME_SIZE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den))
                .map_err(|e| format!("SetUINT64(MF_MT_FRAME_RATE) failed: {e}"))?;
            mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("SetUINT64(MF_MT_PIXEL_ASPECT_RATIO) failed: {e}"))?;
            mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)
                .map_err(|e| format!("SetUINT32(MF_MT_DEFAULT_STRIDE) failed: {e}"))?;
            let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        }
        Ok(mt)
    }

    fn try_add_audio_stream(
        writer: &IMFSinkWriter,
        cfg: &MfRecorderConfig,
    ) -> Result<u32, String> {
        let sample_rate = cfg.normalized_audio_sample_rate();
        let channels = cfg.normalized_audio_channels() as u32;
        let avg_bytes_per_sec = cfg.normalized_aac_bytes_per_sec();

        // SAFETY: Standard Media Foundation factory calls & attribute setup.
        let audio_out = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("MFCreateMediaType(audio out) failed: {e}"))?;
        unsafe {
            audio_out
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| format!("SetGUID(audio out major) failed: {e}"))?;
            audio_out
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                .map_err(|e| format!("SetGUID(MFAudioFormat_AAC) failed: {e}"))?;
            audio_out
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(|e| format!("SetUINT32(audio out bits) failed: {e}"))?;
            audio_out
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)
                .map_err(|e| format!("SetUINT32(audio out rate) failed: {e}"))?;
            audio_out
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
                .map_err(|e| format!("SetUINT32(audio out channels) failed: {e}"))?;
            audio_out
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes_per_sec)
                .map_err(|e| format!("SetUINT32(audio out bitrate) failed: {e}"))?;
            let _ = audio_out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0);
        }

        // SAFETY: `audio_out` is a valid `IMFMediaType`.
        let stream_index = unsafe { writer.AddStream(&audio_out) }
            .map_err(|e| format!("AddStream(AAC) failed: {e}"))?;

        let block_align = channels * 2;
        let pcm_bytes_per_sec = sample_rate * block_align;

        // SAFETY: Standard Media Foundation factory calls & attribute setup.
        let audio_in = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("MFCreateMediaType(audio in) failed: {e}"))?;
        unsafe {
            audio_in
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| format!("SetGUID(audio in major) failed: {e}"))?;
            audio_in
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(|e| format!("SetGUID(MFAudioFormat_PCM) failed: {e}"))?;
            audio_in
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(|e| format!("SetUINT32(audio in bits) failed: {e}"))?;
            audio_in
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)
                .map_err(|e| format!("SetUINT32(audio in rate) failed: {e}"))?;
            audio_in
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
                .map_err(|e| format!("SetUINT32(audio in channels) failed: {e}"))?;
            audio_in
                .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)
                .map_err(|e| format!("SetUINT32(audio in block align) failed: {e}"))?;
            audio_in
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, pcm_bytes_per_sec)
                .map_err(|e| format!("SetUINT32(audio in avg bytes) failed: {e}"))?;
        }

        // SAFETY: `audio_in` is a valid `IMFMediaType` for `stream_index`.
        unsafe { writer.SetInputMediaType(stream_index, &audio_in, None) }
            .map_err(|e| format!("SetInputMediaType(PCM) failed: {e}"))?;

        Ok(stream_index)
    }

    /// Recycled pool of pre-allocated `IMFMediaBuffer`s (checked for sole COM ownership via
    /// `AddRef`/`Release == 1`) so 240 FPS 3.1 MB NV12 frame writes perform ZERO per-frame
    /// `VirtualAlloc`/`VirtualFree` syscalls, kernel page faults, or cross-core TLB shootdowns.
    struct MfBufferPool {
        buffers: Vec<(u32, IMFMediaBuffer)>,
        max_len: usize,
    }

    impl MfBufferPool {
        fn new(max_len: usize) -> Self {
            Self {
                buffers: Vec::with_capacity(max_len),
                max_len,
            }
        }

        #[inline]
        fn is_sole_owner(buf: &IMFMediaBuffer) -> bool {
            let raw = buf.as_raw();
            if raw.is_null() {
                return false;
            }
            // SAFETY: `buf` holds a live COM reference on this thread. Calling `AddRef`
            // immediately followed by `Release` leaves the refcount unchanged and returns
            // the remaining count; `1` guarantees neither MF nor any async MFT holds `buf`.
            unsafe {
                let vtbl = *(raw as *const *const windows::core::IUnknown_Vtbl);
                ((*vtbl).AddRef)(raw);
                let remaining = ((*vtbl).Release)(raw);
                remaining == 1
            }
        }

        fn acquire(&mut self, len: u32) -> Result<IMFMediaBuffer, String> {
            for (cap, buf) in &self.buffers {
                if *cap == len && Self::is_sole_owner(buf) {
                    return Ok(buf.clone());
                }
            }
            // SAFETY: `MFCreateMemoryBuffer` allocates a managed buffer of size `len`.
            let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(len) }
                .map_err(|e| format!("MFCreateMemoryBuffer({len}) failed: {e}"))?;
            if self.buffers.len() < self.max_len {
                self.buffers.push((len, buffer.clone()));
            }
            Ok(buffer)
        }
    }

    fn write_buffer_sample(
        writer: &IMFSinkWriter,
        stream_index: u32,
        data: &[u8],
        timestamp_hns: i64,
        duration_hns: i64,
        pool: Option<&mut MfBufferPool>,
    ) -> Result<(), String> {
        let len = u32::try_from(data.len()).map_err(|_| "sample buffer exceeds u32".to_string())?;
        let buffer: IMFMediaBuffer = match pool {
            Some(p) => p.acquire(len)?,
            None => unsafe { MFCreateMemoryBuffer(len) }
                .map_err(|e| format!("MFCreateMemoryBuffer({len}) failed: {e}"))?,
        };

        // SAFETY: Lock returns a valid writable pointer of at least `len` bytes
        // until `Unlock` is called.
        unsafe {
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buffer
                .Unlock()
                .map_err(|e| format!("IMFMediaBuffer::Unlock failed: {e}"))?;
            buffer
                .SetCurrentLength(len)
                .map_err(|e| format!("IMFMediaBuffer::SetCurrentLength failed: {e}"))?;
        }

        // SAFETY: Standard Media Foundation sample creation and write.
        let sample: IMFSample =
            unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample failed: {e}"))?;
        unsafe {
            sample
                .AddBuffer(&buffer)
                .map_err(|e| format!("IMFSample::AddBuffer failed: {e}"))?;
            sample
                .SetSampleTime(timestamp_hns)
                .map_err(|e| format!("IMFSample::SetSampleTime failed: {e}"))?;
            sample
                .SetSampleDuration(duration_hns)
                .map_err(|e| format!("IMFSample::SetSampleDuration failed: {e}"))?;
            writer
                .WriteSample(stream_index, &sample)
                .map_err(|e| format!("IMFSinkWriter::WriteSample failed: {e}"))?;
        }

        Ok(())
    }

    fn run_encoder_thread(
        cfg: MfRecorderConfig,
        video_rx: Receiver<VideoFrameMsg>,
        audio_rx: Receiver<AudioChunkMsg>,
        recycle_tx: Sender<Vec<u8>>,
        init_tx: Sender<Result<u32, String>>,
        shared: Arc<SharedState>,
    ) -> Result<(), String> {
        let _com = match ComGuard::init() {
            Ok(g) => g,
            Err(e) => {
                let _ = init_tx.send(Err(e.clone()));
                return Err(e);
            }
        };
        if let Err(e) = ensure_mf_started() {
            let _ = init_tx.send(Err(e.clone()));
            return Err(e);
        }

        let (width, height) = cfg.normalized_dimensions();
        let fps_num = cfg.fps_num.max(1);
        let fps_den = cfg.fps_den.max(1);

        // Negotiate best hardware MFT at full requested FPS first:
        // 1. Hardware HEVC (if preferred by OBS profile, e.g. obs_nvenc_hevc_tex)
        // 2. Hardware H.264 High Profile (full FPS up to 240, falling back to 120/60 if rejected)
        // 3. Software H.264 MFT (capped at 60 FPS for Microsoft H.264 encoder limits)
        let mut attempts: Vec<(bool, bool, u32, u32)> = Vec::new();
        if cfg.prefer_hevc {
            attempts.push((true, true, fps_num, fps_den));
            if fps_num > 240 * fps_den {
                attempts.push((true, true, 240, 1));
            }
            if fps_num > 120 * fps_den {
                attempts.push((true, true, 120, 1));
            }
            if fps_num > 60 * fps_den {
                attempts.push((true, true, 60, 1));
            }
        }
        attempts.push((false, true, fps_num, fps_den));
        if fps_num > 240 * fps_den {
            attempts.push((false, true, 240, 1));
        }
        if fps_num > 120 * fps_den {
            attempts.push((false, true, 120, 1));
        }
        if fps_num > 60 * fps_den {
            attempts.push((false, true, 60, 1));
        }
        attempts.push((false, false, fps_num.min(60 * fps_den), fps_den));

        let mut configured_opt = None;
        let mut last_err = String::new();
        for (use_hevc, use_hw, try_num, try_den) in attempts {
            match create_sink_writer_with_mode(
                &cfg, width, height, try_num, try_den, use_hevc, use_hw,
            ) {
                Ok(c) => {
                    configured_opt = Some(c);
                    break;
                }
                Err(err) => {
                    tracing::debug!(
                        use_hevc,
                        use_hw,
                        try_num,
                        try_den,
                        error = %err,
                        "MF encoder candidate unavailable; trying next fallback"
                    );
                    last_err = err;
                }
            }
        }

        let configured = match configured_opt {
            Some(c) => c,
            None => {
                let msg = format!("Media Foundation sink writer init failed: {last_err}");
                let _ = init_tx.send(Err(msg.clone()));
                return Err(msg);
            }
        };

        tracing::info!(
            path = %cfg.output_path.display(),
            codec = configured.codec_name,
            width,
            height,
            fps = configured.negotiated_fps,
            bitrate_bps = cfg.video_bitrate_bps,
            quality_mode = cfg.quality_mode,
            quality_level = cfg.quality_level,
            hardware_transforms = configured.hardware_enabled,
            audio_enabled = configured.audio_stream_index.is_some(),
            "Media Foundation MP4 recorder started"
        );

        let _ = init_tx.send(Ok(configured.negotiated_fps));

        // Scope `sink_writer` explicitly so it is dropped BEFORE `_mf` calls `MFShutdown()`.
        let finalize_result = {
            let ConfiguredSinkWriter {
                writer,
                video_stream_index,
                audio_stream_index,
                ..
            } = configured;

            let mut nv12_scratch = Vec::with_capacity((width * height * 3 / 2) as usize);
            let mut video_buf_pool = MfBufferPool::new(16);
            let mut audio_buf_pool = MfBufferPool::new(8);
            let mut last_video_ts: Option<i64> = None;
            let mut last_audio_ts: Option<i64> = None;
            let mut pending_video: Option<VideoFrameMsg> = None;
            let mut video_closed = false;
            let mut audio_closed = false;
            let mut write_error: Option<String> = None;

            let expected_nv12_len = (width as usize) * (height as usize) * 3 / 2;
            let flush_video_frame = |frame: VideoFrameMsg,
                                     duration_override_hns: Option<i64>,
                                     nv12: &mut Vec<u8>,
                                     buf_pool: &mut MfBufferPool,
                                     last_ts: &mut Option<i64>,
                                     write_err: &mut Option<String>| {
                let sample_slice: &[u8] = match &frame.payload {
                    VideoFramePayload::Nv12(buf)
                        if frame.width == width
                            && frame.height == height
                            && buf.len() == expected_nv12_len =>
                    {
                        // Zero-copy fast path: pre-converted GPU NV12 frame!
                        buf.as_slice()
                    }
                    VideoFramePayload::Nv12(buf) => {
                        rescale_nv12(buf, frame.width, frame.height, width, height, nv12);
                        nv12.as_slice()
                    }
                    VideoFramePayload::Rgba(rgba) => {
                        rgba_to_nv12(rgba, frame.width, frame.height, width, height, nv12);
                        nv12.as_slice()
                    }
                };
                let ts = match *last_ts {
                    Some(prev) if frame.timestamp_hns <= prev => prev + 1,
                    _ => frame.timestamp_hns,
                };
                *last_ts = Some(ts);
                let dur = duration_override_hns
                    .unwrap_or(frame.duration_hns)
                    .max(frame.duration_hns)
                    .max(1);

                if let Err(err) = write_buffer_sample(
                    &writer,
                    video_stream_index,
                    sample_slice,
                    ts,
                    dur,
                    Some(buf_pool),
                ) {
                    tracing::error!(error = %err, "failed to write video sample to MP4");
                    if write_err.is_none() {
                        *write_err = Some(err);
                    }
                    if let VideoFramePayload::Nv12(buf) = frame.payload {
                        let _ = recycle_tx.try_send(buf);
                    }
                    return;
                }
                if let VideoFramePayload::Nv12(buf) = frame.payload {
                    let _ = recycle_tx.try_send(buf);
                }

                let count = shared.frames_encoded.fetch_add(1, Ordering::Relaxed) + 1;
                if count % 8 == 0 {
                    let mut mf_stats = MF_SINK_WRITER_STATISTICS {
                        cb: std::mem::size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
                        ..Default::default()
                    };
                    // SAFETY: `mf_stats.cb` is set to `size_of::<MF_SINK_WRITER_STATISTICS>()`.
                    if unsafe {
                        writer.GetStatistics(video_stream_index, &mut mf_stats).is_ok()
                    } && mf_stats.qwByteCountProcessed > 0
                    {
                        shared
                            .bytes_written
                            .store(mf_stats.qwByteCountProcessed, Ordering::Relaxed);
                    }
                }
            };

            // 1-frame lookahead: when frame N+1 arrives with a wall-clock timestamp after a
            // transient encoder/queue drop, stretch frame N's MP4 sample duration across the exact
            // gap `(next_ts - prev_ts)` so video duration ALWAYS stays 1:1 locked to audio!
            let handle_video = |frame: VideoFrameMsg,
                                pending: &mut Option<VideoFrameMsg>,
                                nv12: &mut Vec<u8>,
                                buf_pool: &mut MfBufferPool,
                                last_ts: &mut Option<i64>,
                                write_err: &mut Option<String>| {
                if let Some(prev) = pending.replace(frame) {
                    let next_ts = pending
                        .as_ref()
                        .map(|f| f.timestamp_hns)
                        .unwrap_or(prev.timestamp_hns + prev.duration_hns);
                    let prev_effective_ts = match *last_ts {
                        Some(p) if prev.timestamp_hns <= p => p + 1,
                        _ => prev.timestamp_hns,
                    };
                    let spanned_dur = (next_ts - prev_effective_ts).max(prev.duration_hns);
                    flush_video_frame(prev, Some(spanned_dur), nv12, buf_pool, last_ts, write_err);
                }
            };

            let handle_audio = |chunk: AudioChunkMsg,
                                buf_pool: &mut MfBufferPool,
                                last_ts: &mut Option<i64>,
                                write_err: &mut Option<String>| {
                let Some(a_idx) = audio_stream_index else {
                    return;
                };
                let ts = match *last_ts {
                    Some(prev) if chunk.timestamp_hns <= prev => prev + 1,
                    _ => chunk.timestamp_hns,
                };
                *last_ts = Some(ts);

                // Reinterpret `Vec<i16>` as little-endian PCM byte slice on Windows (LE).
                let byte_len = chunk.pcm_i16.len() * std::mem::size_of::<i16>();
                // SAFETY: `i16` has no padding and is valid as bytes; Windows is little-endian.
                let pcm_bytes = unsafe {
                    std::slice::from_raw_parts(chunk.pcm_i16.as_ptr() as *const u8, byte_len)
                };

                if let Err(err) = write_buffer_sample(
                    &writer,
                    a_idx,
                    pcm_bytes,
                    ts,
                    chunk.duration_hns,
                    Some(buf_pool),
                ) {
                    tracing::error!(error = %err, "failed to write audio sample to MP4");
                    if write_err.is_none() {
                        *write_err = Some(err);
                    }
                    return;
                }

                shared
                    .audio_samples_encoded
                    .fetch_add(chunk.frames as u64, Ordering::Relaxed);
            };

            while (!video_closed || !audio_closed) && write_error.is_none() {
                if !video_closed && !audio_closed {
                    select! {
                        recv(video_rx) -> msg => match msg {
                            Ok(frame) => handle_video(frame, &mut pending_video, &mut nv12_scratch, &mut video_buf_pool, &mut last_video_ts, &mut write_error),
                            Err(_) => video_closed = true,
                        },
                        recv(audio_rx) -> msg => match msg {
                            Ok(chunk) => handle_audio(chunk, &mut audio_buf_pool, &mut last_audio_ts, &mut write_error),
                            Err(_) => audio_closed = true,
                        },
                    }
                } else if !video_closed {
                    match video_rx.recv() {
                        Ok(frame) => handle_video(frame, &mut pending_video, &mut nv12_scratch, &mut video_buf_pool, &mut last_video_ts, &mut write_error),
                        Err(_) => video_closed = true,
                    }
                } else {
                    match audio_rx.recv() {
                        Ok(chunk) => handle_audio(chunk, &mut audio_buf_pool, &mut last_audio_ts, &mut write_error),
                        Err(_) => audio_closed = true,
                    }
                }
            }

            if write_error.is_none() {
                if let Some(last_frame) = pending_video.take() {
                    flush_video_frame(
                        last_frame,
                        None,
                        &mut nv12_scratch,
                        &mut video_buf_pool,
                        &mut last_video_ts,
                        &mut write_error,
                    );
                }
            } else if let Some(VideoFrameMsg {
                payload: VideoFramePayload::Nv12(buf),
                ..
            }) = pending_video.take()
            {
                let _ = recycle_tx.try_send(buf);
            }

            // SAFETY: Finalize flushes encoders and writes the MP4 `moov` box.
            let fin = unsafe { writer.Finalize() }
                .map_err(|e| format!("IMFSinkWriter::Finalize failed: {e}"));

            if let Ok(meta) = std::fs::metadata(&cfg.output_path) {
                shared.bytes_written.store(meta.len(), Ordering::Relaxed);
            }

            match (fin, write_error) {
                (Err(e), _) => Err(e),
                (Ok(()), Some(e)) => Err(e),
                (Ok(()), None) => Ok(()),
            }
        };

        shared.active.store(false, Ordering::Release);
        finalize_result
    }
}

#[cfg(windows)]
pub use imp::MfMp4Recorder;

// ============================================================================
// Non-Windows Stub Implementation (keeps cross-platform API & docs clean)
// ============================================================================

#[cfg(not(windows))]
mod stub {
    use super::*;

    /// Windows Media Foundation MP4 recorder (Windows-only backend).
    ///
    /// On non-Windows platforms, [`MfMp4Recorder::start`] returns an error
    /// indicating that Media Foundation is unavailable.
    pub struct MfMp4Recorder {
        output_path: PathBuf,
        paused: bool,
    }

    impl MfMp4Recorder {
        /// Attempts to start the Media Foundation recorder (unsupported on
        /// non-Windows platforms).
        pub fn start(_cfg: MfRecorderConfig) -> Result<Self, String> {
            Err("Windows Media Foundation MP4 recording is only supported on Windows".to_string())
        }

        /// Enqueues an `RGBA` video frame (no-op on non-Windows).
        pub fn try_push_video_rgba(
            &self,
            _rgba: Vec<u8>,
            _width: u32,
            _height: u32,
            _timestamp_hns: i64,
            _duration_hns: i64,
        ) -> bool {
            false
        }

        /// Enqueues a pre-converted BT.709 `NV12` video frame (no-op on non-Windows).
        pub fn try_push_video_nv12(
            &self,
            _nv12: Vec<u8>,
            _width: u32,
            _height: u32,
            _timestamp_hns: i64,
            _duration_hns: i64,
        ) -> bool {
            false
        }

        /// Enqueues planar `f32` audio samples (no-op on non-Windows).
        pub fn try_push_audio_planar(
            &self,
            _planes: &[Vec<f32>],
            _frames: usize,
            _timestamp_hns: i64,
        ) {
        }

        /// Drains recycled NV12 buffers (no-op on non-Windows).
        pub fn drain_recycled_buffers(&self, _out: &mut Vec<Vec<u8>>) {}

        /// Returns the active encoded video frame rate.
        #[must_use]
        pub fn actual_fps(&self) -> u32 {
            60
        }

        /// Pauses or resumes recording.
        pub fn set_paused(&self, _paused: bool) {}

        /// Returns whether recording is paused.
        pub fn is_paused(&self) -> bool {
            self.paused
        }

        /// Returns live recorder telemetry.
        pub fn stats(&self) -> MfRecorderStats {
            MfRecorderStats::default()
        }

        /// Stops and finalizes recording.
        pub fn stop(self) -> Result<PathBuf, String> {
            Ok(self.output_path)
        }
    }
}

#[cfg(not(windows))]
pub use stub::MfMp4Recorder;

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_obs_filename_expands_all_obs_tokens_and_sanitizes() {
        let formatted = format_obs_filename_parts(
            "%CCYY-%MM-%DD %hh-%mm-%ss (%YY)",
            2026,
            12,
            8,
            0,
            35,
            12,
        );
        assert_eq!(formatted, "2026-12-08 00-35-12 (26)");

        // Forbidden characters must be sanitized out.
        let dirty = format_obs_filename_parts(
            "rec:%CCYY/%MM\\%DD*%hh?<%mm>|\"%ss\"",
            2026,
            3,
            9,
            14,
            5,
            7,
        );
        assert_eq!(dirty, "rec_2026_03_09_14__05___07_");
        for forbidden in [':', '*', '?', '<', '>', '|', '/', '\\', '"'] {
            assert!(
                !dirty.contains(forbidden),
                "formatted filename still contained forbidden char '{forbidden}': {dirty}"
            );
        }

        // Live wall-clock expansion should replace every token cleanly.
        let live = format_obs_filename("%CCYY-%MM-%DD %hh-%mm-%ss");
        assert_eq!(live.len(), 19, "expected YYYY-MM-DD HH-MM-SS, got '{live}'");
        assert!(!live.contains('%'));
    }

    #[test]
    fn rgba_to_nv12_produces_valid_bt709_dimensions_and_luma() {
        let w = 64u32;
        let h = 48u32;
        let pixel_count = (w * h) as usize;

        // 1. Solid white -> BT.709 limited-range Y = 235, U = 128, V = 128.
        let white_rgba = vec![255u8; pixel_count * 4];
        let mut nv12 = Vec::new();
        rgba_to_nv12(&white_rgba, w, h, w, h, &mut nv12);
        assert_eq!(nv12.len(), (w * h * 3 / 2) as usize);

        let y_len = (w * h) as usize;
        assert!(nv12[..y_len].iter().all(|&y| y == 235));
        assert!(nv12[y_len..].iter().all(|&uv| uv == 128));

        // 2. Solid black -> BT.709 limited-range Y = 16, U = 128, V = 128.
        let mut black_rgba = vec![0u8; pixel_count * 4];
        for px in black_rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        rgba_to_nv12(&black_rgba, w, h, w, h, &mut nv12);
        assert_eq!(nv12.len(), (w * h * 3 / 2) as usize);
        assert!(nv12[..y_len].iter().all(|&y| y == 16));
        assert!(nv12[y_len..].iter().all(|&uv| uv == 128));

        // 3. Solid pure red -> Y ~ 63, U ~ 102, V ~ 240.
        let mut red_rgba = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            red_rgba.extend_from_slice(&[255, 0, 0, 255]);
        }
        rgba_to_nv12(&red_rgba, w, h, w, h, &mut nv12);
        assert_eq!(nv12[0], 63);
        assert_eq!(nv12[y_len], 102);
        assert_eq!(nv12[y_len + 1], 240);

        // 4. Rescaling path (64x48 -> 32x24) produces exact target dimensions.
        rgba_to_nv12(&white_rgba, w, h, 32, 24, &mut nv12);
        assert_eq!(nv12.len(), (32 * 24 * 3 / 2) as usize);
        assert!(nv12[..(32 * 24)].iter().all(|&y| y == 235));
    }

    #[test]
    fn config_normalizes_h264_and_aac_constraints() {
        let cfg = MfRecorderConfig {
            width: 15,
            height: 1081,
            audio_sample_rate: 44_100,
            audio_channels: 1,
            audio_bitrate_bps: 175_000,
            ..Default::default()
        };
        assert_eq!(cfg.normalized_dimensions(), (16, 1080));
        assert_eq!(cfg.normalized_audio_sample_rate(), 44_100);
        assert_eq!(cfg.normalized_audio_channels(), 1);
        assert_eq!(cfg.normalized_aac_bytes_per_sec(), 20_000);
    }

    /// Serializes live hardware Media Foundation tests so parallel cargo test threads
    /// do not contend on consumer GPU NVENC session initialization.
    #[cfg(windows)]
    static MF_HW_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(windows)]
    #[test]
    fn mf_mp4_recorder_writes_real_playable_h264_aac_mp4() {
        let _guard = MF_HW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::f32::consts::TAU;

        let temp_dir = std::env::temp_dir().join(format!(
            "robs_mf_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp test dir");
        let output_path = temp_dir.join("test_recording.mp4");

        let width = 320u32;
        let height = 240u32;
        let fps = 30u32;
        let sample_rate = 48_000u32;
        let frame_dur_hns = 10_000_000i64 / fps as i64;

        let cfg = MfRecorderConfig {
            output_path: output_path.clone(),
            width,
            height,
            fps_num: fps,
            fps_den: 1,
            video_bitrate_bps: 2_000_000,
            audio_sample_rate: sample_rate,
            audio_channels: 2,
            audio_bitrate_bps: 192_000,
            ..Default::default()
        };

        let recorder = MfMp4Recorder::start(cfg).expect("MfMp4Recorder::start should succeed");
        assert!(recorder.stats().active);
        assert!(!recorder.is_paused());

        // Push 20 animated 320x240 RGBA8 frames + matching 48 kHz stereo 440 Hz sine audio.
        let audio_frames_per_video = (sample_rate / fps) as usize; // 1600 samples per 1/30s
        let mut audio_sample_cursor = 0u64;

        for frame_idx in 0..20u64 {
            let mut rgba = Vec::with_capacity((width * height * 4) as usize);
            let phase = (frame_idx * 12) as u8;
            for y in 0..height {
                for x in 0..width {
                    let r = ((x as u8).wrapping_add(phase)) & 0xFF;
                    let g = ((y as u8).wrapping_add(phase.wrapping_mul(2))) & 0xFF;
                    let b = phase.wrapping_mul(3);
                    rgba.extend_from_slice(&[r, g, b, 255]);
                }
            }

            let video_ts = (frame_idx as i64) * frame_dur_hns;
            recorder.try_push_video_rgba(rgba, width, height, video_ts, frame_dur_hns);

            let mut left = Vec::with_capacity(audio_frames_per_video);
            let mut right = Vec::with_capacity(audio_frames_per_video);
            for s in 0..audio_frames_per_video {
                let t = (audio_sample_cursor + s as u64) as f32 / sample_rate as f32;
                let v = (TAU * 440.0 * t).sin() * 0.25;
                left.push(v);
                right.push(v);
            }
            let audio_ts =
                (audio_sample_cursor as i64) * 10_000_000 / (sample_rate as i64);
            recorder.try_push_audio_planar(&[left, right], audio_frames_per_video, audio_ts);
            audio_sample_cursor += audio_frames_per_video as u64;

            // Gentle pacing so bounded video queue (cap 4) encodes all 20 frames cleanly.
            std::thread::sleep(Duration::from_millis(12));
        }

        let final_path = recorder.stop().expect("MfMp4Recorder::stop should succeed");
        assert_eq!(final_path, output_path);

        let bytes = std::fs::read(&final_path).expect("read finalized mp4");
        assert!(
            bytes.len() > 4096,
            "expected playable MP4 > 4 KiB, got {} bytes",
            bytes.len()
        );

        let contains_box = |fourcc: &[u8; 4]| bytes.windows(4).any(|w| w == fourcc);
        assert!(contains_box(b"ftyp"), "MP4 missing 'ftyp' box");
        assert!(contains_box(b"moov"), "MP4 missing 'moov' box");
        assert!(contains_box(b"avc1"), "MP4 missing 'avc1' (H.264) box");
        assert!(contains_box(b"mp4a"), "MP4 missing 'mp4a' (AAC) box");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn quality_level_to_qp_and_rescale_nv12_invariants() {
        assert_eq!(quality_level_to_qp(88), 20);
        assert_eq!(quality_level_to_qp(85), 22);
        assert_eq!(quality_level_to_qp(95), 16);
        assert!(quality_level_to_qp(100) < quality_level_to_qp(88));
        assert!(quality_level_to_qp(70) > quality_level_to_qp(88));

        // Verify NV12 rescale preserves uniform Y/U/V values and exact packed length.
        let mut src = vec![0u8; 32 * 16 * 3 / 2];
        src[..32 * 16].fill(180);
        for pair in src[32 * 16..].chunks_exact_mut(2) {
            pair[0] = 90;
            pair[1] = 200;
        }
        let mut dst = Vec::new();
        rescale_nv12(&src, 32, 16, 16, 8, &mut dst);
        assert_eq!(dst.len(), 16 * 8 * 3 / 2);
        assert!(dst[..16 * 8].iter().all(|&y| y == 180));
        for pair in dst[16 * 8..].chunks_exact(2) {
            assert_eq!(pair, [90, 200]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn mf_mp4_recorder_1080p_nv12_high_detail_cqp_bitrate_hevc_and_h264() {
        let _guard = MF_HW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!(
            "robs_mf_hq_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let width = 1920u32;
        let height = 1080u32;
        let fps = 60u32;
        let frame_count = 60u64; // 1.0 second clip
        let frame_dur_hns = 10_000_000i64 / fps as i64;
        let y_len = (width * height) as usize;
        let total_len = y_len * 3 / 2;

        // Pre-build a deterministic realistic high-detail textured gameplay frame (scrolling
        // 3D-like tiled world blocks + crisp HUD edges + subtle surface grain) so we measure
        // real gameplay entropy rather than flat solid colors or pure white-noise static.
        let mut base_y = vec![0u8; y_len + 8192];
        let mut state: u32 = 0x1357_9BDF;
        for (idx, px) in base_y.iter_mut().enumerate() {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let x = (idx as u32) % width;
            let y = (idx as u32) / width;
            // Textured 32x32 voxel-style blocks with fine 4x4 micro-detail + crisp borders.
            let tile = (((x / 32) ^ (y / 32)) & 3) * 28;
            let micro = (((x / 4) + (y / 4) * 3) & 7) * 7;
            let border = if (x % 32 == 0) || (y % 32 == 0) { 45 } else { 0 };
            let grain = (state & 0x1F) as u32;
            *px = (24 + tile + micro + border + grain).clamp(16, 235) as u8;
        }
        let mut base_uv = vec![128u8; y_len / 2 + 8192];
        for (idx, c) in base_uv.iter_mut().enumerate() {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let x = (idx as u32) % width;
            let y = (idx as u32) / width;
            let band = (((x / 48) + (y / 24)) % 5) * 26;
            let jitter = (state & 0x0F) as u32;
            *c = (52 + band + jitter).clamp(16, 240) as u8;
        }

        let mut hevc_q88_mbps = 0.0f64;
        let mut hevc_q70_mbps = 0.0f64;

        for (label, prefer_hevc, quality_level) in [
            ("HEVC_Q88", true, 88u32),
            ("H264_Q88", false, 88u32),
            ("HEVC_Q70", true, 70u32),
        ] {
            let output_path = temp_dir.join(format!("hq_1080p_{label}.mp4"));
            let cfg = MfRecorderConfig {
                output_path: output_path.clone(),
                width,
                height,
                fps_num: fps,
                fps_den: 1,
                video_bitrate_bps: 65_000_000,
                prefer_hevc,
                quality_mode: true,
                quality_level,
                explicit_qp: None,
                quality_vs_speed: 15,
                low_latency: true,
                keyint_sec: 2,
                fragmented: false,
                audio_sample_rate: 48_000,
                audio_channels: 2,
                audio_bitrate_bps: 192_000,
            };

            let t0 = std::time::Instant::now();
            let recorder = MfMp4Recorder::start(cfg)
                .unwrap_or_else(|e| panic!("{label}: MfMp4Recorder::start failed: {e}"));
            let t_started = t0.elapsed();

            for frame_idx in 0..frame_count {
                // Realistic multi-layer gameplay motion: 6 parallax bands moving at distinct
                // speeds/directions (simulating 3D camera movement + moving entities/foliage/HUD)
                // so P-frames cannot collapse to a single global translation vector.
                let mut nv12 = Vec::with_capacity(total_len);
                let band_rows = (height as usize) / 6;
                for band in 0..6usize {
                    let row_start = band * band_rows;
                    let byte_start = row_start * (width as usize);
                    let byte_len = band_rows * (width as usize);
                    let speed = [13usize, 29, 47, 19, 37, 61][band];
                    let shift = ((frame_idx as usize) * speed + band * 173) % 8192;
                    nv12.extend_from_slice(&base_y[byte_start + shift..byte_start + shift + byte_len]);
                }
                let uv_band_rows = (height as usize / 2) / 6;
                for band in 0..6usize {
                    let row_start = band * uv_band_rows;
                    let byte_start = row_start * (width as usize);
                    let byte_len = uv_band_rows * (width as usize);
                    let speed = [14usize, 30, 48, 20, 38, 62][band];
                    let shift = ((frame_idx as usize) * speed + band * 174) % 8192;
                    nv12.extend_from_slice(
                        &base_uv[byte_start + shift..byte_start + shift + byte_len],
                    );
                }

                let ts = (frame_idx as i64) * frame_dur_hns;
                // Wait only if the bounded 24-slot queue is close to full so zero frames drop.
                while frame_idx.saturating_sub(recorder.stats().frames_encoded) >= 20 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                recorder.try_push_video_nv12(nv12, width, height, ts, frame_dur_hns);
            }
            let t_pushed = t0.elapsed();

            let stats_before_stop = recorder.stats();
            let final_path = recorder
                .stop()
                .unwrap_or_else(|e| panic!("{label}: stop failed: {e}"));
            let t_total = t0.elapsed();
            let encode_secs = (t_total - t_started).as_secs_f64();
            let encode_fps = (frame_count as f64) / encode_secs.max(1e-6);
            let file_bytes = std::fs::metadata(&final_path).unwrap().len();
            let mbps = (file_bytes as f64 * 8.0) / 1_000_000.0; // 1.0s clip

            eprintln!(
                "[{label}] encoded={} dropped={} bytes={} ({mbps:.2} Mbps) start={:.2}s push={:.2}s total={:.2}s (~{encode_fps:.1} fps)",
                stats_before_stop.frames_encoded,
                stats_before_stop.frames_dropped,
                file_bytes,
                t_started.as_secs_f64(),
                t_pushed.as_secs_f64(),
                t_total.as_secs_f64(),
            );

            // Inspect with ffprobe if installed on the test machine.
            if let Ok(out) = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=codec_name,width,height,bit_rate,color_space,color_range,color_primaries,color_transfer,nb_frames",
                    "-of",
                    "default=noprint_wrappers=1",
                ])
                .arg(&final_path)
                .output()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                eprintln!("[{label} ffprobe]\n{stdout}");
                assert!(
                    out.status.success(),
                    "{label}: ffprobe failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(
                    stdout.contains("color_space=bt709"),
                    "{label}: missing color_space=bt709 in ffprobe:\n{stdout}"
                );
                assert!(
                    stdout.contains("color_range=tv"),
                    "{label}: missing color_range=tv in ffprobe:\n{stdout}"
                );
                assert!(
                    stdout.contains("color_primaries=bt709"),
                    "{label}: missing color_primaries=bt709 in ffprobe:\n{stdout}"
                );
                assert!(
                    stdout.contains("color_transfer=bt709"),
                    "{label}: missing color_transfer=bt709 in ffprobe:\n{stdout}"
                );
            }

            if quality_level == 88 {
                assert!(
                    mbps >= 35.0,
                    "{label}: expected high-detail 1080p60 CQP clip >= 35 Mbps, got {mbps:.2} Mbps ({file_bytes} bytes)"
                );
                if prefer_hevc {
                    hevc_q88_mbps = mbps;
                }
            } else {
                hevc_q70_mbps = mbps;
            }
        }

        // Verify CQP quality scaling is genuinely active on the hardware MFT:
        // quality_level=88 (QP 20) must produce meaningfully higher bitrate than quality_level=70 (QP 31).
        assert!(
            hevc_q88_mbps > hevc_q70_mbps * 1.5,
            "expected HEVC Q88 ({hevc_q88_mbps:.2} Mbps) >> HEVC Q70 ({hevc_q70_mbps:.2} Mbps)"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(windows)]
    #[test]
    fn mf_recorder_writes_playable_hybrid_and_fragmented_mov() {
        let temp_dir =
            std::env::temp_dir().join(format!("robs_mf_mov_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let width = 320u32;
        let height = 180u32;
        let fps = 60u32;
        let frames = 30usize; // 0.5 s
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = ((x * 255) / width) as u8;
                rgba[idx + 1] = ((y * 255) / height) as u8;
                rgba[idx + 2] = 160;
                rgba[idx + 3] = 255;
            }
        }
        let mut nv12 = Vec::new();
        rgba_to_nv12(&rgba, width, height, width, height, &mut nv12);

        for (label, file_name, fragmented) in [
            ("hybrid_mov", "hybrid_test.mov", false),
            ("fragmented_mov", "fragmented_test.mov", true),
        ] {
            let path = temp_dir.join(file_name);
            let cfg = MfRecorderConfig {
                output_path: path.clone(),
                width,
                height,
                fps_num: fps,
                fps_den: 1,
                video_bitrate_bps: 4_000_000,
                prefer_hevc: false,
                quality_mode: true,
                quality_level: 85,
                explicit_qp: Some(20),
                quality_vs_speed: 15,
                low_latency: true,
                keyint_sec: 1,
                fragmented,
                audio_sample_rate: 48_000,
                audio_channels: 2,
                audio_bitrate_bps: 192_000,
            };
            let rec = MfMp4Recorder::start(cfg)
                .unwrap_or_else(|e| panic!("{label}: failed to start MfMp4Recorder: {e}"));
            let dur_hns = 10_000_000i64 / i64::from(fps);
            for i in 0..frames {
                rec.try_push_video_nv12(nv12.clone(), width, height, (i as i64) * dur_hns, dur_hns);
            }
            let finalized = rec
                .stop()
                .unwrap_or_else(|e| panic!("{label}: finalize failed: {e}"));
            let meta = std::fs::metadata(&finalized).expect("mov file exists");
            assert!(
                meta.len() > 1024,
                "{label}: expected non-empty playable MOV, got {} bytes",
                meta.len()
            );

            if let Ok(out) = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=codec_name,width,height,nb_frames,duration",
                    "-of",
                    "default=noprint_wrappers=1",
                ])
                .arg(&finalized)
                .output()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                eprintln!("[{label}] bytes={} ffprobe:\n{stdout}", meta.len());
                assert!(
                    out.status.success(),
                    "{label}: ffprobe rejected {}: {}",
                    finalized.display(),
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(
                    stdout.contains("width=320") && stdout.contains("height=180"),
                    "{label}: unexpected ffprobe output:\n{stdout}"
                );
                assert!(
                    stdout.contains("nb_frames=30") || stdout.contains("duration=0.5"),
                    "{label}: expected 30 frames / 0.5s duration:\n{stdout}"
                );
            }
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(windows)]
    #[test]
    fn dropped_high_fps_video_frames_preserve_exact_av_sync_duration() {
        let temp_dir = std::env::temp_dir().join(format!(
            "robs_mf_av_sync_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&temp_dir);
        let path = temp_dir.join("av_sync_240fps.mp4");

        let cfg = MfRecorderConfig {
            output_path: path.clone(),
            width: 320,
            height: 180,
            fps_num: 240,
            fps_den: 1,
            video_bitrate_bps: 4_000_000,
            quality_mode: false,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            audio_bitrate_bps: 160_000,
            ..MfRecorderConfig::default()
        };

        let rec = MfMp4Recorder::start(cfg).expect("start 240 FPS recorder");
        let fps = i128::from(rec.actual_fps().max(1));
        let mut rgba = vec![0u8; 320 * 180 * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 60;
            px[1] = 140;
            px[2] = 220;
            px[3] = 255;
        }

        // Simulate 1.0 second of recording where every 3rd video frame is dropped by a GPU spike,
        // while audio runs smoothly for the full 1.0 second (47 quanta × 1024 samples @ 48 kHz).
        let total_slots = fps as u64;
        for slot in 0..total_slots {
            if slot % 3 == 1 {
                continue; // simulated drop!
            }
            let ts_hns = (i128::from(slot) * 10_000_000 / fps) as i64;
            let next_ts_hns = (i128::from(slot + 1) * 10_000_000 / fps) as i64;
            let dur_hns = (next_ts_hns - ts_hns).max(1);
            while !rec.try_push_video_rgba(rgba.clone(), 320, 180, ts_hns, dur_hns) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let silent = vec![vec![0.0f32; 1024], vec![0.0f32; 1024]];
        for q in 0..47u64 {
            let sample_idx = q * 1024;
            let ts_hns = (i128::from(sample_idx) * 10_000_000 / 48_000) as i64;
            rec.try_push_audio_planar(&silent, 1024, ts_hns);
        }

        let finalized = rec.stop().expect("finalize MP4");
        if let Ok(out) = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,duration",
                "-of",
                "csv=p=0",
            ])
            .arg(&finalized)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut v_dur: Option<f64> = None;
                let mut a_dur: Option<f64> = None;
                for line in text.lines() {
                    let mut parts = line.split(',');
                    match (parts.next(), parts.next().and_then(|s| s.parse::<f64>().ok())) {
                        (Some("video"), Some(d)) => v_dur = Some(d),
                        (Some("audio"), Some(d)) => a_dur = Some(d),
                        _ => {}
                    }
                }
                if let (Some(vd), Some(ad)) = (v_dur, a_dur) {
                    let drift = (vd - ad).abs();
                    assert!(
                        drift < 0.08,
                        "video ({vd:.3}s) and audio ({ad:.3}s) drifted by {drift:.3}s despite dropped frames!"
                    );
                }
            }
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
