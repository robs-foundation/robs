//! Encoded media packet representation, codec identifiers, and H.264/HEVC
//! bitstream utilities.
//!
//! [`EncoderPacket`] carries reference-counted compressed payloads alongside
//! presentation/decode timestamps, rational timebases, keyframe flags, and
//! congestion-dropping priorities modeled after broadcast streaming pipelines.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Media stream classification for an [`EncoderPacket`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PacketKind {
    /// Compressed or raw video frame packet.
    Video,
    /// Compressed or raw audio frame packet.
    Audio,
}

/// Frame drop priority derived from NAL unit reference semantics.
///
/// Higher values represent packets that are more critical for decoder state
/// continuity (for example, IDR keyframes and parameter sets are [`Highest`](Self::Highest),
/// whereas non-reference B-frames are [`Disposable`](Self::Disposable)).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NalPriority {
    /// Non-reference frame that can be dropped without affecting subsequent frames.
    Disposable = 0,
    /// Low-priority reference frame.
    Low = 1,
    /// Standard reference frame (e.g., non-IDR P/B reference slice).
    High = 2,
    /// Critical decoder refresh frame (IDR keyframe, SPS, PPS, VPS, or audio frame).
    Highest = 3,
}

/// Supported video codec identifiers across encoders, muxers, and services.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    /// ITU-T H.264 / MPEG-4 AVC.
    H264,
    /// ITU-T H.265 / High Efficiency Video Coding.
    Hevc,
    /// AOMedia Video 1.
    Av1,
    /// Motion JPEG (independent JPEG frames).
    Mjpeg,
    /// Uncompressed 8-bit packed RGBA frames.
    RawRgba,
}

/// Supported audio codec identifiers across encoders, muxers, and services.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioCodec {
    /// Advanced Audio Coding (MPEG-4 AAC-LC).
    Aac,
    /// IETF Opus low-latency audio codec.
    Opus,
    /// Uncompressed 32-bit floating-point PCM.
    PcmF32,
    /// Uncompressed signed 16-bit little-endian PCM.
    PcmS16,
}

/// A single encoded video or audio packet produced by an encoder and consumed
/// by interleavers, muxers, replay buffers, and streaming outputs.
#[derive(Clone, Debug)]
pub struct EncoderPacket {
    /// Reference-counted compressed (or raw) packet payload bytes.
    pub data: Arc<[u8]>,
    /// Whether this packet belongs to a video or audio elementary stream.
    pub kind: PacketKind,
    /// Zero-based track index within its media kind (e.g. audio tracks `0..6`).
    pub track_idx: usize,
    /// Presentation timestamp in rational timebase ticks (`timebase_num / timebase_den`).
    pub pts: i64,
    /// Decode timestamp in rational timebase ticks (`timebase_num / timebase_den`).
    pub dts: i64,
    /// Rational timebase numerator (seconds per tick numerator, e.g. `fps_den` or `1`).
    pub timebase_num: u32,
    /// Rational timebase denominator (ticks per second denominator, e.g. `fps_num` or `sample_rate`).
    pub timebase_den: u32,
    /// Decode timestamp converted to microseconds for cross-track interleaving.
    pub dts_usec: i64,
    /// Monotonic system clock timestamp in microseconds when the packet was produced.
    pub sys_dts_usec: i64,
    /// `true` if this packet is a random-access keyframe (e.g. IDR / IRAP / intra frame).
    pub keyframe: bool,
    /// Inherent priority of this packet based on bitstream reference dependencies.
    pub priority: NalPriority,
    /// Minimum priority threshold required to avoid dropping this packet during congestion.
    pub drop_priority: NalPriority,
}

impl EncoderPacket {
    /// Converts [`Self::pts`] into microseconds using `timebase_num / timebase_den`.
    ///
    /// Uses 128-bit intermediate arithmetic to prevent overflow. Returns `0` if
    /// `timebase_den` is zero.
    #[must_use]
    pub fn pts_usec(&self) -> i64 {
        if self.timebase_den == 0 {
            return 0;
        }
        let num = i128::from(self.pts) * i128::from(self.timebase_num) * 1_000_000i128;
        let den = i128::from(self.timebase_den);
        let us = num / den;
        us.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Returns the composition time offset (`pts - dts`) in timebase ticks.
    #[must_use]
    pub fn cts_offset_ticks(&self) -> i64 {
        self.pts.saturating_sub(self.dts)
    }

    /// Returns the payload size in bytes.
    #[must_use]
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// Returns a shallow clone (sharing the `Arc<[u8]>` payload) with timestamps
    /// rebased by subtracting the given base offsets:
    ///
    /// - `pts = self.pts - pts_offset`
    /// - `dts = self.dts - dts_offset`
    /// - `dts_usec = self.dts_usec - dts_usec_offset`
    #[must_use]
    pub fn with_rebased_timestamps(
        &self,
        pts_offset: i64,
        dts_offset: i64,
        dts_usec_offset: i64,
    ) -> Self {
        let mut cloned = self.clone();
        cloned.pts = self.pts.saturating_sub(pts_offset);
        cloned.dts = self.dts.saturating_sub(dts_offset);
        cloned.dts_usec = self.dts_usec.saturating_sub(dts_usec_offset);
        cloned
    }
}

/// Finds the next Annex-B start code (`00 00 00 01` or `00 00 01`) starting at or
/// after `from`. Returns `(start_code_offset, start_code_len)`.
fn find_annexb_start_code(buf: &[u8], from: usize) -> Option<(usize, usize)> {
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

/// Extracts individual NAL unit slices from an Annex-B byte stream (stripping
/// 3-byte and 4-byte start codes and omitting empty units).
pub(crate) fn split_annexb_nalus(annexb: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let Some((first_pos, first_len)) = find_annexb_start_code(annexb, 0) else {
        return nalus;
    };

    let mut nalu_start = first_pos + first_len;
    while nalu_start < annexb.len() {
        match find_annexb_start_code(annexb, nalu_start) {
            Some((next_pos, next_len)) => {
                if next_pos > nalu_start {
                    nalus.push(&annexb[nalu_start..next_pos]);
                }
                nalu_start = next_pos + next_len;
            }
            None => {
                nalus.push(&annexb[nalu_start..]);
                break;
            }
        }
    }
    nalus
}

/// Attempts to parse a 4-byte big-endian length-prefixed AVCC/HVCC sample into
/// individual NAL unit slices. Returns `None` if the framing is not valid AVCC/HVCC.
fn split_length_prefixed_nalus(avcc: &[u8]) -> Option<Vec<&[u8]>> {
    if avcc.len() < 5 {
        return None;
    }
    let mut pos = 0usize;
    let mut nalus = Vec::new();
    while pos < avcc.len() {
        if pos + 4 > avcc.len() {
            return None;
        }
        let len = u32::from_be_bytes([avcc[pos], avcc[pos + 1], avcc[pos + 2], avcc[pos + 3]])
            as usize;
        pos += 4;
        if len == 0 || pos + len > avcc.len() {
            return None;
        }
        nalus.push(&avcc[pos..pos + len]);
        pos += len;
    }
    if nalus.is_empty() {
        None
    } else {
        Some(nalus)
    }
}

/// Extracts NAL units from either Annex-B or 4-byte length-prefixed AVCC/HVCC input.
fn extract_nalus(data: &[u8]) -> Vec<&[u8]> {
    let starts_with_4byte_annexb = data.len() >= 4
        && data[0] == 0x00
        && data[1] == 0x00
        && data[2] == 0x00
        && data[3] == 0x01;

    if starts_with_4byte_annexb {
        return split_annexb_nalus(data);
    }

    // Try 4-byte big-endian AVCC/HVCC framing first so a 256..=511 byte AVCC NALU
    // (whose length prefix begins with `00 00 01 xx`) is not misclassified as a
    // 3-byte Annex-B start code.
    if let Some(avcc_nalus) = split_length_prefixed_nalus(data)
        && avcc_nalus
            .iter()
            .all(|nalu| nalu.first().is_some_and(|&h| (h & 0x80) == 0))
    {
        return avcc_nalus;
    }

    split_annexb_nalus(data)
}

/// Parses an H.264/AVC packet (Annex-B or 4-byte length-prefixed AVCC) to
/// determine whether it contains an IDR keyframe and its [`NalPriority`].
///
/// Classification follows ITU-T H.264 NAL unit header semantics:
/// - IDR slice (`nal_unit_type == 5`) -> `(true, NalPriority::Highest)`
/// - SPS/PPS parameter sets (`nal_unit_type == 7 | 8`) -> elevates priority to [`NalPriority::Highest`]
/// - Non-IDR VCL slice (`nal_unit_type == 1..=4`) with `nal_ref_idc > 0` -> `(false, NalPriority::High)`
/// - Non-IDR VCL slice with `nal_ref_idc == 0` -> `(false, NalPriority::Disposable)`
///
/// Returns `(false, NalPriority::Disposable)` when no recognizable NAL units are present.
#[must_use]
pub fn parse_avc_nal_priority(annexb_or_avcc: &[u8]) -> (bool, NalPriority) {
    let nalus = extract_nalus(annexb_or_avcc);
    if nalus.is_empty() {
        return (false, NalPriority::Disposable);
    }

    let mut keyframe = false;
    let mut highest_priority = NalPriority::Disposable;

    for nalu in nalus {
        let Some(&header) = nalu.first() else {
            continue;
        };
        let nal_ref_idc = (header >> 5) & 0x03;
        let nal_type = header & 0x1F;

        let prio = match nal_type {
            // Coded slice of an IDR picture.
            5 => {
                keyframe = true;
                NalPriority::Highest
            }
            // SPS (7) or PPS (8) parameter sets.
            7 | 8 => NalPriority::Highest,
            // Non-IDR coded slice or slice data partitions A/B/C.
            1..=4 => {
                if nal_ref_idc > 0 {
                    NalPriority::High
                } else {
                    NalPriority::Disposable
                }
            }
            // SEI (6), AUD (9), filler (12), etc.
            _ => NalPriority::Disposable,
        };

        if prio > highest_priority {
            highest_priority = prio;
        }
    }

    (keyframe, highest_priority)
}

/// Parses an H.265/HEVC packet (Annex-B or 4-byte length-prefixed HVCC) to
/// determine whether it contains an IRAP keyframe and its [`NalPriority`].
///
/// Classification follows ITU-T H.265 2-byte NAL unit header semantics:
/// - IRAP pictures (`nal_unit_type` in `16..=21`: BLA, IDR, CRA) -> `(true, NalPriority::Highest)`
/// - Parameter sets (`32..=34`: VPS, SPS, PPS) -> elevates priority to [`NalPriority::Highest`]
/// - Reference VCL pictures (`1, 3, 5, 7, 9`) -> `(false, NalPriority::High)`
/// - Non-reference VCL pictures (`0, 2, 4, 6, 8`) and non-VCL metadata -> [`NalPriority::Disposable`]
#[must_use]
pub fn parse_hevc_nal_priority(annexb_or_hvcc: &[u8]) -> (bool, NalPriority) {
    let nalus = extract_nalus(annexb_or_hvcc);
    if nalus.is_empty() {
        return (false, NalPriority::Disposable);
    }

    let mut keyframe = false;
    let mut highest_priority = NalPriority::Disposable;

    for nalu in nalus {
        if nalu.len() < 2 {
            continue;
        }
        let nal_type = (nalu[0] >> 1) & 0x3F;

        let prio = match nal_type {
            // BLA_W_LP..=CRA_NUT (IRAP random-access keyframes).
            16..=21 => {
                keyframe = true;
                NalPriority::Highest
            }
            // VPS (32), SPS (33), PPS (34).
            32..=34 => NalPriority::Highest,
            // Reference trailing / TSA / STSA / RADL / RASL pictures.
            1 | 3 | 5 | 7 | 9 => NalPriority::High,
            // Non-reference pictures (0, 2, 4, 6, 8) and SEI/AUD/filler.
            _ => NalPriority::Disposable,
        };

        if prio > highest_priority {
            highest_priority = prio;
        }
    }

    (keyframe, highest_priority)
}

/// Converts an Annex-B byte stream (3-byte `00 00 01` or 4-byte `00 00 00 01`
/// start codes) into 4-byte big-endian length-prefixed AVCC/HVCC sample bytes.
///
/// Returns an empty `Vec` if no Annex-B start codes are present.
#[must_use]
pub fn annexb_to_avcc(annexb: &[u8]) -> Vec<u8> {
    let nalus = split_annexb_nalus(annexb);
    let total_len: usize = nalus.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total_len);

    for nalu in nalus {
        let len_u32 = u32::try_from(nalu.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len_u32.to_be_bytes());
        out.extend_from_slice(nalu);
    }

    out
}

/// Converts an Annex-B H.264/HEVC payload into 4-byte length-prefixed AVCC/HVCC framing if
/// Annex-B start codes are present; returns `None` if `data` is already valid AVCC/HVCC.
#[must_use]
pub fn ensure_avcc(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() >= 4
        && data[0] == 0x00
        && data[1] == 0x00
        && data[2] == 0x00
        && data[3] == 0x01
    {
        return Some(annexb_to_avcc(data));
    }

    // Preserve packets already in valid 4-byte length-prefixed AVCC/HVCC framing
    // (avoiding misclassifying a 256..=511 byte AVCC NALU starting with `00 00 01 xx`).
    if let Some(avcc_nalus) = split_length_prefixed_nalus(data)
        && avcc_nalus
            .iter()
            .all(|nalu| nalu.first().is_some_and(|&h| (h & 0x80) == 0))
    {
        return None;
    }

    if data.len() >= 3 && data[0] == 0x00 && data[1] == 0x00 && data[2] == 0x01 {
        return Some(annexb_to_avcc(data));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_packet() -> EncoderPacket {
        EncoderPacket {
            data: Arc::from([1u8, 2, 3, 4]),
            kind: PacketKind::Video,
            track_idx: 0,
            pts: 62,
            dts: 60,
            timebase_num: 1,
            timebase_den: 60,
            dts_usec: 1_000_000,
            sys_dts_usec: 1_000_050,
            keyframe: true,
            priority: NalPriority::Highest,
            drop_priority: NalPriority::Highest,
        }
    }

    #[test]
    fn packet_helpers_and_timestamp_math() {
        let pkt = sample_packet();
        assert_eq!(pkt.size(), 4);
        assert_eq!(pkt.cts_offset_ticks(), 2);
        // 62 * 1_000_000 / 60 = 1_033_333
        assert_eq!(pkt.pts_usec(), 1_033_333);

        // Rebase preserves payload Arc and CTS offset.
        let rebased = pkt.with_rebased_timestamps(60, 60, 1_000_000);
        assert!(Arc::ptr_eq(&pkt.data, &rebased.data));
        assert_eq!(rebased.pts, 2);
        assert_eq!(rebased.dts, 0);
        assert_eq!(rebased.dts_usec, 0);
        assert_eq!(rebased.cts_offset_ticks(), 2);
        assert_eq!(rebased.sys_dts_usec, 1_000_050);

        // Zero timebase_den never panics.
        let mut zero_tb = pkt.clone();
        zero_tb.timebase_den = 0;
        assert_eq!(zero_tb.pts_usec(), 0);

        // Negative priming audio PTS converts cleanly without overflow.
        let priming = EncoderPacket {
            kind: PacketKind::Audio,
            pts: -1024,
            dts: -1024,
            timebase_num: 1,
            timebase_den: 48_000,
            dts_usec: -21_333,
            ..pkt
        };
        assert_eq!(priming.pts_usec(), -21_333);
    }

    #[test]
    fn nal_priority_ordering() {
        assert!(NalPriority::Disposable < NalPriority::Low);
        assert!(NalPriority::Low < NalPriority::High);
        assert!(NalPriority::High < NalPriority::Highest);
        assert_eq!(NalPriority::Disposable as u8, 0);
        assert_eq!(NalPriority::Low as u8, 1);
        assert_eq!(NalPriority::High as u8, 2);
        assert_eq!(NalPriority::Highest as u8, 3);
    }

    #[test]
    fn parse_avc_annexb_idr_ref_and_disposable() {
        // SPS + PPS + IDR (mixed 4-byte and 3-byte start codes)
        let idr = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, // SPS
            0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
            0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR slice (type 5)
        ];
        assert_eq!(parse_avc_nal_priority(&idr), (true, NalPriority::Highest));

        // AUD (type 9, ref_idc 0) + Non-IDR reference slice (type 1, ref_idc 2 -> 0x41)
        let p_ref = [
            0x00, 0x00, 0x00, 0x01, 0x09, 0xF0, // AUD
            0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x12, // Non-IDR ref slice
        ];
        assert_eq!(parse_avc_nal_priority(&p_ref), (false, NalPriority::High));

        // Non-IDR reference with ref_idc = 1 (0x21)
        let ref_idc_1 = [0x00, 0x00, 0x01, 0x21, 0x9A];
        assert_eq!(parse_avc_nal_priority(&ref_idc_1), (false, NalPriority::High));

        // Non-IDR disposable slice (type 1, ref_idc 0 -> 0x01)
        let b_disp = [0x00, 0x00, 0x00, 0x01, 0x01, 0x9E, 0x04];
        assert_eq!(parse_avc_nal_priority(&b_disp), (false, NalPriority::Disposable));

        // Empty or invalid buffer
        assert_eq!(parse_avc_nal_priority(&[]), (false, NalPriority::Disposable));
        assert_eq!(parse_avc_nal_priority(&[0xFF, 0xAA]), (false, NalPriority::Disposable));
    }

    #[test]
    fn parse_avc_avcc_format() {
        let avcc_idr = [0x00, 0x00, 0x00, 0x03, 0x65, 0x88, 0x84];
        assert_eq!(parse_avc_nal_priority(&avcc_idr), (true, NalPriority::Highest));

        let avcc_ref = [0x00, 0x00, 0x00, 0x03, 0x41, 0x9A, 0x00];
        assert_eq!(parse_avc_nal_priority(&avcc_ref), (false, NalPriority::High));

        let avcc_disp = [0x00, 0x00, 0x00, 0x03, 0x01, 0x9E, 0x00];
        assert_eq!(parse_avc_nal_priority(&avcc_disp), (false, NalPriority::Disposable));

        // 300-byte AVCC IDR NALU whose length prefix (0x0000012C) starts with `00 00 01`.
        let mut avcc_300 = Vec::with_capacity(304);
        avcc_300.extend_from_slice(&300u32.to_be_bytes());
        avcc_300.push(0x65);
        avcc_300.resize(304, 0xAA);
        assert_eq!(parse_avc_nal_priority(&avcc_300), (true, NalPriority::Highest));
    }

    #[test]
    fn parse_hevc_annexb_and_hvcc() {
        // IDR_W_RADL: nal_type = 19 -> b0 = 19 << 1 = 0x26, b1 = 0x01
        let idr = [0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0x00];
        assert_eq!(parse_hevc_nal_priority(&idr), (true, NalPriority::Highest));

        // TRAIL_R: nal_type = 1 -> b0 = 0x02, b1 = 0x01
        let trail_r = [0x00, 0x00, 0x01, 0x02, 0x01, 0xD0];
        assert_eq!(parse_hevc_nal_priority(&trail_r), (false, NalPriority::High));

        // TRAIL_N: nal_type = 0 -> b0 = 0x00, b1 = 0x01 (in HVCC framing)
        let trail_n = [0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0xD0];
        assert_eq!(parse_hevc_nal_priority(&trail_n), (false, NalPriority::Disposable));
    }

    #[test]
    fn annexb_to_avcc_converts_3_and_4_byte_start_codes() {
        let annexb = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // 4-byte SPS
            0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // 3-byte PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // 2-byte IDR
        ];

        let avcc = annexb_to_avcc(&annexb);
        let expected = [
            0x00, 0x00, 0x00, 0x04, 0x67, 0x42, 0x00, 0x1E,
            0x00, 0x00, 0x00, 0x03, 0x68, 0xCE, 0x3C,
            0x00, 0x00, 0x00, 0x02, 0x65, 0x88,
        ];
        assert_eq!(avcc, expected);
        // Round-trip priority parsing on AVCC output matches Annex-B.
        assert_eq!(parse_avc_nal_priority(&avcc), (true, NalPriority::Highest));
        assert!(annexb_to_avcc(&[]).is_empty());
        assert!(annexb_to_avcc(&[0x12, 0x34, 0x56]).is_empty());
    }
}
