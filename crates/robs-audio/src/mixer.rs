//! Six-track planar `f32` audio mixer with per-source resampling, filtering,
//! timestamp drift smoothing, monitoring, routing, and volume metering.
//!
//! [`AudioMixer`] processes audio in fixed [`AUDIO_FRAME_SIZE`] (`1024`-sample)
//! quanta across up to [`MAX_AUDIO_TRACKS`] (`6`) independent output tracks and
//! an auxiliary monitoring bus ([`MixedAudioTick::monitor_mix`]).
//!
//! Each registered source runs through the OBS-compatible processing chain:
//! 1. Sample-rate conversion & speaker-layout remixing ([`AudioResampler`])
//! 2. Constant-power sine-law stereo balance ([`AudioFrame::apply_balance_sine_law`])
//! 3. Optional mono downmix ([`AudioFrame::downmix_to_mono_in_place`])
//! 4. Per-source DSP filter chain ([`AudioFilterChain`])
//! 5. Post-filter volume metering ([`Volmeter`])
//! 6. Timestamp drift smoothing & sync offset buffering into output and/or monitor rings
//! 7. Selective 6-track mixing via `mixers_mask` with effective volume/mute/PTM/PTT gain
//! 8. Output clamping and NaN/Inf sanitization to `[-1.0, 1.0]`

use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;

use robs_core::ids::SourceId;
use robs_core::types::{AudioInfo, MonitoringType, SpeakerLayout};
use serde::{Deserialize, Serialize};

use crate::buffer::{
    AUDIO_FRAME_SIZE, AudioFrame, MAX_AUDIO_TRACKS, audio_frames_to_ns, ns_to_audio_frames,
};
use crate::filters::AudioFilterChain;
use crate::resampler::AudioResampler;
use crate::volmeter::{MeterDecayRate, PeakMeterType, Volmeter, VolmeterSnapshot};

/// Timestamp drift tolerance in nanoseconds (`70 ms`) within which incoming
/// frames snap smoothly without inserting silence or trimming samples.
const TS_SMOOTHING_THRESHOLD_NS: i128 = 70_000_000;

/// Timestamp discontinuity threshold in nanoseconds (`2.0 s`) beyond which
/// stale buffered audio is discarded and the stream clock is re-anchored.
const TS_JUMP_RESET_THRESHOLD_NS: i128 = 2_000_000_000;

/// Maximum ring-buffer retention duration in seconds per source.
const MAX_RING_DURATION_SEC: usize = 2;

/// Minimum ring-buffer capacity in sample frames regardless of sample rate.
const MIN_RING_FRAMES: usize = AUDIO_FRAME_SIZE * 8;

/// Maximum extra buffered latency (above any configured positive `sync_offset_ms`)
/// retained after a [`AudioMixer::mix_tick`] drain before trimming stale backlog
/// (`4 * 1024 ≈ 85 ms` at 48 kHz).
const LIVE_LATENCY_CAP_FRAMES: usize = AUDIO_FRAME_SIZE * 4;

/// Target retained jitter cushion (above any configured positive `sync_offset_ms`)
/// when trimming stale backlog (`2 * 1024 ≈ 42 ms` at 48 kHz).
const LIVE_LATENCY_TARGET_FRAMES: usize = AUDIO_FRAME_SIZE * 2;

/// Per-source mixing, routing, synchronization, monitoring, and gating configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceMixerConfig {
    /// Linear volume multiplier (`1.0` = `0 dB`, `0.0` = silence).
    pub volume: f32,
    /// Explicit user mute toggle.
    pub muted: bool,
    /// Stereo balance in `[0.0, 1.0]` (`0.0` = hard left, `0.5` = center, `1.0` = hard right).
    pub balance: f32,
    /// When `true`, downmixes multi-channel audio to mono across all planes.
    pub force_mono: bool,
    /// Synchronization offset in milliseconds (positive delays audio, negative advances).
    pub sync_offset_ms: i64,
    /// Bitmask selecting destination output tracks (bits `0..6` map to tracks `0..6`).
    pub mixers_mask: u8,
    /// Audio monitoring mode (`None`, `MonitorOnly`, or `MonitorAndOutput`).
    pub monitoring: MonitoringType,
    /// Whether push-to-mute gating is enabled.
    pub push_to_mute: bool,
    /// Whether the push-to-mute hotkey is currently held.
    pub ptm_active: bool,
    /// Whether push-to-talk gating is enabled.
    pub push_to_talk: bool,
    /// Whether the push-to-talk hotkey is currently held.
    pub ptt_active: bool,
}

impl Default for SourceMixerConfig {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            balance: 0.5,
            force_mono: false,
            sync_offset_ms: 0,
            mixers_mask: 0b0011_1111,
            monitoring: MonitoringType::None,
            push_to_mute: false,
            ptm_active: false,
            push_to_talk: false,
            ptt_active: false,
        }
    }
}

impl SourceMixerConfig {
    /// Returns `true` if this source is effectively silenced by mute,
    /// push-to-mute, or push-to-talk state.
    #[must_use]
    pub fn effective_muted(&self) -> bool {
        self.muted
            || (self.push_to_mute && self.ptm_active)
            || (self.push_to_talk && !self.ptt_active)
    }

    /// Returns the effective non-negative finite gain multiplier after applying
    /// [`Self::effective_muted`].
    #[must_use]
    fn effective_gain(&self) -> f32 {
        if self.effective_muted() || !self.volume.is_finite() {
            0.0
        } else {
            self.volume.max(0.0)
        }
    }
}

/// Output produced by a single [`AudioMixer::mix_tick`] quantum (`1024` sample frames).
#[derive(Clone, Debug)]
pub struct MixedAudioTick {
    /// Monotonic presentation timestamp of the first sample frame in nanoseconds.
    pub timestamp_ns: u64,
    /// Six independent mixed output tracks, clamped and sanitized to `[-1.0, 1.0]`.
    pub tracks: [AudioFrame; MAX_AUDIO_TRACKS],
    /// Post-filter monitored audio summed across monitored sources, clamped and
    /// sanitized to `[-1.0, 1.0]`.
    pub monitor_mix: AudioFrame,
}

/// Per-channel planar FIFO ring buffer with OBS-style timestamp drift smoothing
/// and bounded latency capping.
#[derive(Clone, Debug)]
struct PlanarRingBuffer {
    planes: Vec<VecDeque<f32>>,
    max_frames: usize,
    sample_rate: u32,
    expected_ts_ns: Option<i128>,
    primed_sync_offset_ms: i64,
}

impl PlanarRingBuffer {
    fn new(channels: usize, sample_rate: u32) -> Self {
        let max_frames = (sample_rate as usize)
            .saturating_mul(MAX_RING_DURATION_SEC)
            .max(MIN_RING_FRAMES);
        let planes = (0..channels)
            .map(|_| VecDeque::with_capacity(AUDIO_FRAME_SIZE * 4))
            .collect();
        Self {
            planes,
            max_frames,
            sample_rate,
            expected_ts_ns: None,
            primed_sync_offset_ms: 0,
        }
    }

    fn buffered_frames(&self) -> usize {
        self.planes.first().map_or(0, VecDeque::len)
    }

    fn clear(&mut self) {
        for plane in &mut self.planes {
            plane.clear();
        }
        self.expected_ts_ns = None;
        self.primed_sync_offset_ms = 0;
    }

    /// Called by [`AudioMixer::mix_tick`] when this ring had zero buffered frames
    /// for an entire mixing quantum (meaning `mix_tick` already emitted silence).
    ///
    /// Windows WASAPI desktop and per-process loopback streams stop delivering
    /// packets during quiet periods. Clearing `expected_ts_ns` lets the next real
    /// audio packet re-anchor cleanly instead of triggering duplicate
    /// `push_silence(gap_frames)` injection that would permanently delay game audio
    /// relative to continuously-streaming microphone inputs.
    fn on_empty_tick(&mut self) {
        self.expected_ts_ns = None;
        self.primed_sync_offset_ms = 0;
    }

    /// Advances `expected_ts_ns` by the duration of `missing_frames` of silence
    /// emitted when [`AudioMixer::mix_tick`] partially drained this ring.
    fn account_for_underrun(&mut self, missing_frames: usize) {
        if missing_frames == 0 {
            return;
        }
        if let Some(expected) = self.expected_ts_ns {
            let missing_ns = i128::from(audio_frames_to_ns(self.sample_rate, missing_frames));
            self.expected_ts_ns = Some(expected + missing_ns);
        }
    }

    /// Bounds steady-state ring latency after draining a mixing quantum so a
    /// transient capture burst, startup backlog, or UI hitch cannot leave a source
    /// permanently hundreds of milliseconds behind video or other audio channels.
    fn trim_excess_latency(&mut self, sync_offset_ms: i64) {
        let sync_offset_frames = if sync_offset_ms > 0 {
            ns_to_audio_frames(
                self.sample_rate,
                (sync_offset_ms as u64).saturating_mul(1_000_000),
            )
            .min(self.max_frames / 2)
        } else {
            0
        };
        let cap = sync_offset_frames
            .saturating_add(LIVE_LATENCY_CAP_FRAMES)
            .min(self.max_frames);
        let len = self.buffered_frames();
        if len > cap {
            let target = sync_offset_frames
                .saturating_add(LIVE_LATENCY_TARGET_FRAMES)
                .min(cap);
            let drop_count = len.saturating_sub(target);
            self.discard(drop_count);
        }
    }

    fn push_silence(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let clamped = count.min(self.max_frames);
        for plane in &mut self.planes {
            plane.extend(std::iter::repeat_n(0.0_f32, clamped));
        }
        self.enforce_cap();
    }

    fn push_frame(&mut self, frame: &AudioFrame, sync_offset_ms: i64) {
        if frame.frames == 0 || self.planes.is_empty() {
            return;
        }

        // Apply initial positive sync offset as leading silence when no clock
        // timestamp is driving alignment, or when sync_offset_ms increases on a
        // fresh stream.
        if self.expected_ts_ns.is_none()
            && self.buffered_frames() == 0
            && sync_offset_ms > 0
            && self.primed_sync_offset_ms != sync_offset_ms
        {
            let delay_ns = (sync_offset_ms as u64).saturating_mul(1_000_000);
            let delay_frames = ns_to_audio_frames(self.sample_rate, delay_ns)
                .min(self.max_frames / 2);
            self.push_silence(delay_frames);
            self.primed_sync_offset_ms = sync_offset_ms;
        }

        let mut start_sample = 0_usize;

        // Perform OBS-style timestamp drift smoothing whenever the source
        // provides non-zero stream timestamps.
        if frame.timestamp_ns > 0 {
            let effective_ts =
                i128::from(frame.timestamp_ns) + i128::from(sync_offset_ms) * 1_000_000_i128;
            let dur_ns = i128::from(audio_frames_to_ns(self.sample_rate, frame.frames));

            if let Some(expected) = self.expected_ts_ns {
                let drift = effective_ts - expected;
                let abs_drift = drift.abs();

                if abs_drift <= TS_SMOOTHING_THRESHOLD_NS {
                    // Within 70 ms tolerance: snap smoothly and preserve sample continuity.
                    self.expected_ts_ns = Some(expected + dur_ns);
                } else if abs_drift > TS_JUMP_RESET_THRESHOLD_NS {
                    // Discontinuity > 2 seconds: flush stale audio and re-anchor.
                    for plane in &mut self.planes {
                        plane.clear();
                    }
                    self.expected_ts_ns = Some(effective_ts + dur_ns);
                } else if drift > 0 {
                    // Moderate forward gap (70 ms ..= 2 s): bridge with silence.
                    let gap_frames =
                        ns_to_audio_frames(self.sample_rate, drift as u64).min(self.max_frames);
                    self.push_silence(gap_frames);
                    self.expected_ts_ns = Some(effective_ts + dur_ns);
                } else {
                    // Moderate backward overlap (-2 s .. -70 ms): trim overlapping samples.
                    let overlap_frames = ns_to_audio_frames(self.sample_rate, (-drift) as u64);
                    if overlap_frames >= frame.frames {
                        // Entire frame overlaps already-buffered audio; skip it.
                        return;
                    }
                    start_sample = overlap_frames;
                    self.expected_ts_ns = Some(effective_ts + dur_ns);
                }
            } else {
                self.expected_ts_ns = Some(effective_ts + dur_ns);
            }
        }

        let channel_count = self.planes.len().min(frame.planes.len());
        for ch in 0..channel_count {
            let src = &frame.planes[ch];
            let end = src.len().min(frame.frames);
            if start_sample < end {
                self.planes[ch].extend(&src[start_sample..end]);
            }
        }
        // Pad any extra target planes with silence if the incoming frame had fewer planes.
        let pushed_len = frame.frames.saturating_sub(start_sample);
        for ch in channel_count..self.planes.len() {
            self.planes[ch].extend(std::iter::repeat_n(0.0_f32, pushed_len));
        }

        self.enforce_cap();
    }

    fn enforce_cap(&mut self) {
        let len = self.buffered_frames();
        if len > self.max_frames {
            let drop_count = len - self.max_frames;
            for plane in &mut self.planes {
                let actual_drop = drop_count.min(plane.len());
                plane.drain(..actual_drop);
            }
        }
    }

    /// Discards up to `count` sample frames from every plane with zero heap allocation.
    fn discard(&mut self, count: usize) {
        for plane in &mut self.planes {
            let drop_n = plane.len().min(count);
            plane.drain(..drop_n);
        }
    }

    /// Drains up to `count` sample frames directly into all enabled destination tracks in
    /// `tracks` (scaled by `gain`) using contiguous [`VecDeque::as_slices`] loops — zero
    /// intermediate [`AudioFrame`] heap allocation per source.
    fn drain_mix_add_tracks(
        &mut self,
        count: usize,
        gain: f32,
        mask: u8,
        tracks: &mut [AudioFrame; MAX_AUDIO_TRACKS],
    ) {
        for (ch, src) in self.planes.iter_mut().enumerate() {
            let available = src.len().min(count);
            if available == 0 {
                continue;
            }
            {
                let (first, second) = src.as_slices();
                let n1 = first.len().min(available);
                let n2 = available - n1;
                let s1 = &first[..n1];
                let s2 = &second[..n2];
                for (track_idx, track) in tracks.iter_mut().enumerate() {
                    if (mask & (1_u8 << track_idx)) == 0 {
                        continue;
                    }
                    if let Some(dst_plane) = track.planes.get_mut(ch) {
                        let d1_len = dst_plane.len().min(n1);
                        for (d, &s) in dst_plane[..d1_len].iter_mut().zip(&s1[..d1_len]) {
                            *d += s * gain;
                        }
                        if n2 > 0 && dst_plane.len() > n1 {
                            let d2_end = dst_plane.len().min(n1 + n2);
                            let d2_len = d2_end - n1;
                            for (d, &s) in dst_plane[n1..d2_end].iter_mut().zip(&s2[..d2_len]) {
                                *d += s * gain;
                            }
                        }
                    }
                }
            }
            src.drain(..available);
        }
    }

    /// Drains up to `count` sample frames directly into a single destination [`AudioFrame`]
    /// (scaled by `gain`) using contiguous slices with zero intermediate allocation.
    fn drain_mix_add_single(&mut self, count: usize, gain: f32, dst: &mut AudioFrame) {
        for (ch, src) in self.planes.iter_mut().enumerate() {
            let available = src.len().min(count);
            if available == 0 {
                continue;
            }
            if let Some(dst_plane) = dst.planes.get_mut(ch) {
                let (first, second) = src.as_slices();
                let n1 = first.len().min(available);
                let n2 = available - n1;
                let d1_len = dst_plane.len().min(n1);
                for (d, &s) in dst_plane[..d1_len].iter_mut().zip(&first[..d1_len]) {
                    *d += s * gain;
                }
                if n2 > 0 && dst_plane.len() > n1 {
                    let d2_end = dst_plane.len().min(n1 + n2);
                    let d2_len = d2_end - n1;
                    for (d, &s) in dst_plane[n1..d2_end].iter_mut().zip(&second[..d2_len]) {
                        *d += s * gain;
                    }
                }
            }
            src.drain(..available);
        }
    }
}

/// Internal per-source mixer channel state.
struct SourceAudioChannel {
    config: SourceMixerConfig,
    resampler: AudioResampler,
    filters: AudioFilterChain,
    output_ring: PlanarRingBuffer,
    monitor_ring: PlanarRingBuffer,
    volmeter: Volmeter,
}

impl SourceAudioChannel {
    fn new(
        info: AudioInfo,
        config: SourceMixerConfig,
        peak_type: PeakMeterType,
        decay_rate: MeterDecayRate,
    ) -> Self {
        let channels = info.speakers.channels();
        Self {
            config,
            resampler: AudioResampler::new(info.sample_rate, info.speakers),
            filters: AudioFilterChain::new(),
            output_ring: PlanarRingBuffer::new(channels, info.sample_rate),
            monitor_ring: PlanarRingBuffer::new(channels, info.sample_rate),
            volmeter: Volmeter::new(peak_type, decay_rate),
        }
    }
}

/// Clean-room 6-track planar `f32` audio mixer for ROBS.
pub struct AudioMixer {
    info: AudioInfo,
    current_ts_ns: u64,
    peak_type: PeakMeterType,
    decay_rate: MeterDecayRate,
    channels: HashMap<SourceId, SourceAudioChannel>,
}

impl Default for AudioMixer {
    fn default() -> Self {
        Self::new(AudioInfo::default())
    }
}

impl AudioMixer {
    /// Creates a new [`AudioMixer`] configured for the given [`AudioInfo`].
    #[must_use]
    pub fn new(info: AudioInfo) -> Self {
        Self {
            info,
            current_ts_ns: 0,
            peak_type: PeakMeterType::default(),
            decay_rate: MeterDecayRate::default(),
            channels: HashMap::new(),
        }
    }

    /// Returns the mixer's global [`AudioInfo`] (sample rate and speaker layout).
    #[must_use]
    pub fn info(&self) -> &AudioInfo {
        &self.info
    }

    /// Returns the current monotonic mixer timestamp in nanoseconds.
    #[must_use]
    pub fn current_timestamp_ns(&self) -> u64 {
        self.current_ts_ns
    }

    /// Returns the number of currently registered audio sources.
    #[must_use]
    pub fn source_count(&self) -> usize {
        self.channels.len()
    }

    /// Registers a new audio source channel with the given [`SourceMixerConfig`].
    ///
    /// If `id` was already registered, its channel state is replaced cleanly.
    pub fn register_source(&mut self, id: SourceId, cfg: SourceMixerConfig) {
        let channel = SourceAudioChannel::new(self.info, cfg, self.peak_type, self.decay_rate);
        self.channels.insert(id, channel);
    }

    /// Removes a source and discards its buffered audio, filters, and meter state.
    pub fn remove_source(&mut self, id: SourceId) {
        self.channels.remove(&id);
    }

    /// Discards any stale queued samples across all source rings without altering source
    /// registrations, filter state, or meter ballistics (used when starting a fresh recording
    /// so audio begins aligned with `t = 0` video instead of playing back stale pre-record backlog).
    pub fn clear_buffered_audio(&mut self) {
        for ch in self.channels.values_mut() {
            ch.output_ring.clear();
        }
    }

    /// Updates the [`SourceMixerConfig`] for an existing source.
    ///
    /// If monitoring mode changes away from output or monitoring, any stale
    /// samples in the newly inactive ring buffer are cleared.
    pub fn update_source_config(&mut self, id: SourceId, cfg: SourceMixerConfig) {
        if let Some(ch) = self.channels.get_mut(&id) {
            if cfg.monitoring == MonitoringType::MonitorOnly {
                ch.output_ring.clear();
            }
            if cfg.monitoring == MonitoringType::None {
                ch.monitor_ring.clear();
            }
            ch.config = cfg;
        }
    }

    /// Returns a shared reference to a registered source's [`SourceMixerConfig`].
    #[must_use]
    pub fn source_config(&self, id: SourceId) -> Option<&SourceMixerConfig> {
        self.channels.get(&id).map(|ch| &ch.config)
    }

    /// Returns a mutable reference to a source's [`AudioFilterChain`] for
    /// inserting, reordering, or configuring DSP filters.
    pub fn source_filters_mut(&mut self, id: SourceId) -> Option<&mut AudioFilterChain> {
        self.channels.get_mut(&id).map(|ch| &mut ch.filters)
    }

    /// Updates peak detection mode and decay ballistics across all existing
    /// and future source volmeters.
    pub fn set_meter_settings(&mut self, peak_type: PeakMeterType, decay: MeterDecayRate) {
        self.peak_type = peak_type;
        self.decay_rate = decay;
        for ch in self.channels.values_mut() {
            ch.volmeter.set_peak_type(peak_type);
            ch.volmeter.set_decay_rate(decay);
        }
    }

    /// Pushes a raw [`AudioFrame`] from source `id` through its per-source
    /// processing pipeline:
    ///
    /// 1. Resamples and remixes to the mixer's `(sample_rate, speakers)`.
    /// 2. Applies constant-power sine-law stereo balance.
    /// 3. Downmixes to mono in place when `force_mono` is enabled.
    /// 4. Runs the source's [`AudioFilterChain`].
    /// 5. Feeds the post-filter [`Volmeter`] with the source's current volume and mute state.
    /// 6. Buffers into the output ring (unless [`MonitoringType::MonitorOnly`])
    ///    and into the monitor ring (if [`MonitoringType::MonitorOnly`] or
    ///    [`MonitoringType::MonitorAndOutput`]).
    ///
    /// Frames for unregistered sources or with zero frames are ignored.
    pub fn push_source_audio(&mut self, id: SourceId, frame: &AudioFrame) {
        let Some(ch) = self.channels.get_mut(&id) else {
            return;
        };
        if frame.frames == 0 {
            return;
        }

        // 1. Resample & remix channels into mixer format.
        let mut processed = ch.resampler.process(frame);
        if processed.frames == 0 {
            return;
        }

        // 2. Apply sine-law stereo balance.
        processed.apply_balance_sine_law(ch.config.balance);

        // 3. Apply force-mono downmix when requested.
        if ch.config.force_mono {
            processed.downmix_to_mono_in_place();
        }

        // 4. Execute per-source DSP filter chain.
        ch.filters.process(&mut processed);

        // 5. Feed post-filter volmeter with current volume & effective mute state.
        let effective_muted = ch.config.effective_muted();
        ch.volmeter
            .process(&processed, ch.config.volume, effective_muted);

        // 6. Push to output ring and/or monitor ring according to MonitoringType.
        let sync_offset_ms = ch.config.sync_offset_ms;
        if ch.config.monitoring != MonitoringType::MonitorOnly {
            ch.output_ring.push_frame(&processed, sync_offset_ms);
        }
        if matches!(
            ch.config.monitoring,
            MonitoringType::MonitorOnly | MonitoringType::MonitorAndOutput
        ) {
            ch.monitor_ring.push_frame(&processed, sync_offset_ms);
        }
    }

    /// Owned variant of [`Self::push_source_audio`] that avoids cloning `frame` completely
    /// when its sample rate and channel layout already match the mixer's format (the common
    /// 48 kHz Stereo path).
    pub fn push_source_audio_owned(&mut self, id: SourceId, frame: AudioFrame) {
        let Some(ch) = self.channels.get_mut(&id) else {
            return;
        };
        if frame.frames == 0 {
            return;
        }

        // 1. Zero-clone bypass when already matching mixer format; otherwise resample & remix.
        let mut processed = if frame.sample_rate == self.info.sample_rate
            && frame.layout == self.info.speakers
            && frame.planes.len() == self.info.speakers.channels()
        {
            frame
        } else {
            ch.resampler.process(&frame)
        };
        if processed.frames == 0 {
            return;
        }

        // 2. Apply sine-law stereo balance.
        processed.apply_balance_sine_law(ch.config.balance);

        // 3. Apply force-mono downmix when requested.
        if ch.config.force_mono {
            processed.downmix_to_mono_in_place();
        }

        // 4. Execute per-source DSP filter chain.
        ch.filters.process(&mut processed);

        // 5. Feed post-filter volmeter with current volume & effective mute state.
        let effective_muted = ch.config.effective_muted();
        ch.volmeter
            .process(&processed, ch.config.volume, effective_muted);

        // 6. Push to output ring and/or monitor ring according to MonitoringType.
        let sync_offset_ms = ch.config.sync_offset_ms;
        if ch.config.monitoring != MonitoringType::MonitorOnly {
            ch.output_ring.push_frame(&processed, sync_offset_ms);
        }
        if matches!(
            ch.config.monitoring,
            MonitoringType::MonitorOnly | MonitoringType::MonitorAndOutput
        ) {
            ch.monitor_ring.push_frame(&processed, sync_offset_ms);
        }
    }

    /// Mixes one [`AUDIO_FRAME_SIZE`] (`1024`-sample) audio quantum across all
    /// registered sources into 6 output tracks and the monitoring bus.
    ///
    /// - Drains up to `1024` frames directly from each source's ring buffers into enabled
    ///   tracks without per-source temporary [`AudioFrame`] allocations.
    /// - Clamps and sanitizes (`NaN`/`Inf` -> `0.0`, finite -> `[-1.0, 1.0]`) only tracks
    ///   that received audio during this quantum.
    /// - Advances the monotonic mixer timestamp by one tick and advances every
    ///   source's volmeter ballistics by `AUDIO_FRAME_SIZE / sample_rate` seconds.
    #[must_use]
    pub fn mix_tick(&mut self) -> MixedAudioTick {
        let tick_ts = self.current_ts_ns;
        let sample_rate = self.info.sample_rate;
        let layout = self.info.speakers;

        let mut out = MixedAudioTick {
            timestamp_ns: tick_ts,
            tracks: std::array::from_fn(|_| {
                AudioFrame::silence(sample_rate, layout, AUDIO_FRAME_SIZE, tick_ts)
            }),
            monitor_mix: AudioFrame::silence(sample_rate, layout, AUDIO_FRAME_SIZE, tick_ts),
        };
        self.mix_tick_into_prepared(&mut out);
        out
    }

    /// Zero-allocation variant of [`Self::mix_tick`] that reuses an existing [`MixedAudioTick`]
    /// buffer across audio quanta.
    pub fn mix_tick_into(&mut self, out: &mut MixedAudioTick) {
        let tick_ts = self.current_ts_ns;
        let sample_rate = self.info.sample_rate;
        let layout = self.info.speakers;
        out.timestamp_ns = tick_ts;
        for track in &mut out.tracks {
            track.reset_to_silence(sample_rate, layout, AUDIO_FRAME_SIZE, tick_ts);
        }
        out.monitor_mix
            .reset_to_silence(sample_rate, layout, AUDIO_FRAME_SIZE, tick_ts);
        self.mix_tick_into_prepared(out);
    }

    fn mix_tick_into_prepared(&mut self, out: &mut MixedAudioTick) {
        let sample_rate = self.info.sample_rate;
        let dt_sec = if sample_rate > 0 {
            AUDIO_FRAME_SIZE as f32 / sample_rate as f32
        } else {
            0.0
        };

        let mut dirty_tracks_mask: u8 = 0;
        let mut monitor_dirty = false;

        for ch in self.channels.values_mut() {
            let gain = ch.config.effective_gain();
            let mask = ch.config.mixers_mask;
            let sync_offset_ms = ch.config.sync_offset_ms;

            // Drain output ring directly into enabled tracks (or discard zero-alloc if muted/unrouted).
            let out_avail = ch.output_ring.buffered_frames();
            if out_avail > 0 {
                let drained = out_avail.min(AUDIO_FRAME_SIZE);
                if gain > 0.0 && mask != 0 && ch.config.monitoring != MonitoringType::MonitorOnly {
                    ch.output_ring
                        .drain_mix_add_tracks(AUDIO_FRAME_SIZE, gain, mask, &mut out.tracks);
                    dirty_tracks_mask |= mask;
                } else {
                    ch.output_ring.discard(AUDIO_FRAME_SIZE);
                }
                if drained < AUDIO_FRAME_SIZE {
                    ch.output_ring
                        .account_for_underrun(AUDIO_FRAME_SIZE - drained);
                } else {
                    ch.output_ring.trim_excess_latency(sync_offset_ms);
                }
            } else {
                ch.output_ring.on_empty_tick();
            }

            // Drain monitor ring directly into monitor_mix (or discard zero-alloc).
            let mon_avail = ch.monitor_ring.buffered_frames();
            if mon_avail > 0 {
                let drained = mon_avail.min(AUDIO_FRAME_SIZE);
                if gain > 0.0
                    && matches!(
                        ch.config.monitoring,
                        MonitoringType::MonitorOnly | MonitoringType::MonitorAndOutput
                    )
                {
                    ch.monitor_ring
                        .drain_mix_add_single(AUDIO_FRAME_SIZE, gain, &mut out.monitor_mix);
                    monitor_dirty = true;
                } else {
                    ch.monitor_ring.discard(AUDIO_FRAME_SIZE);
                }
                if drained < AUDIO_FRAME_SIZE {
                    ch.monitor_ring
                        .account_for_underrun(AUDIO_FRAME_SIZE - drained);
                } else {
                    ch.monitor_ring.trim_excess_latency(sync_offset_ms);
                }
            } else {
                ch.monitor_ring.on_empty_tick();
            }

            // Advance meter decay / hold / VU integration / idle ballistics.
            ch.volmeter.tick_ballistics(dt_sec);
        }

        // Clamp and sanitize only tracks that actually received mixed samples.
        for (idx, track) in out.tracks.iter_mut().enumerate() {
            if (dirty_tracks_mask & (1_u8 << idx)) != 0 {
                track.clamp_and_sanitize();
            }
        }
        if monitor_dirty {
            out.monitor_mix.clamp_and_sanitize();
        }

        // Advance monotonic mixer clock.
        self.current_ts_ns = self
            .current_ts_ns
            .saturating_add(audio_frames_to_ns(sample_rate, AUDIO_FRAME_SIZE));
    }

    /// Returns the latest [`VolmeterSnapshot`] for source `id`, if registered.
    #[must_use]
    pub fn volmeter_snapshot(&self, id: SourceId) -> Option<VolmeterSnapshot> {
        self.channels.get(&id).map(|ch| ch.volmeter.snapshot())
    }

    /// Returns `(SourceId, VolmeterSnapshot)` pairs for all registered sources.
    #[must_use]
    pub fn all_volmeters(&self) -> Vec<(SourceId, VolmeterSnapshot)> {
        self.channels
            .iter()
            .map(|(&id, ch)| (id, ch.volmeter.snapshot()))
            .collect()
    }

    /// Advances volmeter ballistics across all registered sources by `dt_sec`
    /// seconds without draining audio buffers (for UI refresh when idle).
    pub fn tick_idle_meters(&mut self, dt_sec: f32) {
        for ch in self.channels.values_mut() {
            ch.volmeter.tick_ballistics(dt_sec);
        }
    }
}

/// Generates a phase-continuous planar sine-wave [`AudioFrame`] across all
/// channels of `layout`.
///
/// Updates `phase_offset` in place (wrapped into `[0, 2π)`) so consecutive
/// calls produce an uninterrupted waveform for deterministic DSP tests and
/// synthetic audio capture sources.
#[must_use]
pub fn generate_sine_frame(
    freq_hz: f32,
    amplitude: f32,
    sample_rate: u32,
    layout: SpeakerLayout,
    frames: usize,
    phase_offset: &mut f32,
    timestamp_ns: u64,
) -> AudioFrame {
    let mut frame = AudioFrame::silence(sample_rate, layout, frames, timestamp_ns);
    if frames == 0 || sample_rate == 0 {
        return frame;
    }

    let phase_inc = TAU * freq_hz / (sample_rate as f32);
    let mut phase = *phase_offset;

    for i in 0..frames {
        let sample = amplitude * phase.sin();
        for plane in &mut frame.planes {
            plane[i] = sample;
        }
        phase = (phase + phase_inc).rem_euclid(TAU);
    }

    *phase_offset = phase;
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fader::mul_to_db;

    fn dc_frame(
        value: f32,
        sample_rate: u32,
        layout: SpeakerLayout,
        frames: usize,
        ts_ns: u64,
    ) -> AudioFrame {
        let mut frame = AudioFrame::silence(sample_rate, layout, frames, ts_ns);
        for plane in &mut frame.planes {
            plane.fill(value);
        }
        frame
    }

    #[test]
    fn source_mixer_config_defaults_and_effective_muted() {
        let cfg = SourceMixerConfig::default();
        assert!((cfg.volume - 1.0).abs() < 1e-6);
        assert!(!cfg.muted);
        assert!((cfg.balance - 0.5).abs() < 1e-6);
        assert!(!cfg.force_mono);
        assert_eq!(cfg.sync_offset_ms, 0);
        assert_eq!(cfg.mixers_mask, 0b0011_1111);
        assert_eq!(cfg.monitoring, MonitoringType::None);
        assert!(!cfg.effective_muted());

        // Explicit mute.
        assert!(SourceMixerConfig { muted: true, ..cfg.clone() }.effective_muted());

        // Push-to-mute active vs inactive.
        assert!(!SourceMixerConfig { push_to_mute: true, ptm_active: false, ..cfg.clone() }
            .effective_muted());
        assert!(SourceMixerConfig { push_to_mute: true, ptm_active: true, ..cfg.clone() }
            .effective_muted());

        // Push-to-talk active vs inactive.
        assert!(SourceMixerConfig { push_to_talk: true, ptt_active: false, ..cfg.clone() }
            .effective_muted());
        assert!(!SourceMixerConfig { push_to_talk: true, ptt_active: true, ..cfg }
            .effective_muted());
    }

    #[test]
    fn six_track_selective_routing_via_mixers_mask() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let src_a = SourceId::new();
        let src_b = SourceId::new();

        // Source A -> tracks 0 and 2 (0b0000_0101), amplitude 0.4, volume 0.5 => +0.2.
        mixer.register_source(
            src_a,
            SourceMixerConfig {
                volume: 0.5,
                mixers_mask: 0b0000_0101,
                ..SourceMixerConfig::default()
            },
        );
        // Source B -> tracks 2 and 5 (0b0010_0100), amplitude 0.3, volume 1.0 => +0.3.
        mixer.register_source(
            src_b,
            SourceMixerConfig {
                volume: 1.0,
                mixers_mask: 0b0010_0100,
                ..SourceMixerConfig::default()
            },
        );

        mixer.push_source_audio(
            src_a,
            &dc_frame(0.4, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );
        mixer.push_source_audio(
            src_b,
            &dc_frame(0.3, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );

        let tick = mixer.mix_tick();
        assert_eq!(tick.timestamp_ns, 0);
        assert_eq!(
            mixer.current_timestamp_ns(),
            audio_frames_to_ns(48_000, AUDIO_FRAME_SIZE)
        );

        let expected = [0.2_f32, 0.0, 0.5, 0.0, 0.0, 0.3];
        for (track_idx, &exp) in expected.iter().enumerate() {
            assert_eq!(tick.tracks[track_idx].frames, AUDIO_FRAME_SIZE);
            for ch in 0..2 {
                assert!(
                    (tick.tracks[track_idx].planes[ch][0] - exp).abs() < 1e-5,
                    "track {track_idx} ch {ch}: expected {exp}, got {}",
                    tick.tracks[track_idx].planes[ch][0]
                );
            }
        }
        // Neither source has monitoring enabled.
        assert!(tick.monitor_mix.planes.iter().flatten().all(|&s| s == 0.0));
    }

    #[test]
    fn monitor_only_skips_output_tracks_and_appears_in_monitor_mix() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let mon_only = SourceId::new();
        let mon_and_out = SourceId::new();

        mixer.register_source(
            mon_only,
            SourceMixerConfig {
                volume: 1.0,
                mixers_mask: 0b0011_1111,
                monitoring: MonitoringType::MonitorOnly,
                ..SourceMixerConfig::default()
            },
        );
        mixer.register_source(
            mon_and_out,
            SourceMixerConfig {
                volume: 1.0,
                mixers_mask: 0b0000_0001,
                monitoring: MonitoringType::MonitorAndOutput,
                ..SourceMixerConfig::default()
            },
        );

        mixer.push_source_audio(
            mon_only,
            &dc_frame(0.25, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );
        mixer.push_source_audio(
            mon_and_out,
            &dc_frame(0.15, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );

        let tick = mixer.mix_tick();

        // Track 0 receives ONLY `mon_and_out` (0.15), never `mon_only`.
        assert!((tick.tracks[0].planes[0][0] - 0.15).abs() < 1e-5);
        // Tracks 1..6 receive nothing because `mon_only` skips output tracks.
        for track in &tick.tracks[1..] {
            assert!(track.planes.iter().flatten().all(|&s| s == 0.0));
        }

        // `monitor_mix` receives BOTH `mon_only` (0.25) + `mon_and_out` (0.15) = 0.40.
        assert!((tick.monitor_mix.planes[0][0] - 0.40).abs() < 1e-5);
        assert!((tick.monitor_mix.planes[1][0] - 0.40).abs() < 1e-5);
    }

    #[test]
    fn clipping_clamp_and_nan_sanitization() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let loud_a = SourceId::new();
        let loud_b = SourceId::new();
        let corrupt = SourceId::new();

        for id in [loud_a, loud_b, corrupt] {
            mixer.register_source(
                id,
                SourceMixerConfig {
                    monitoring: MonitoringType::MonitorAndOutput,
                    ..SourceMixerConfig::default()
                },
            );
        }

        // Two full-scale sources summing to +1.8 -> must clamp to +1.0.
        mixer.push_source_audio(
            loud_a,
            &dc_frame(0.9, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );
        mixer.push_source_audio(
            loud_b,
            &dc_frame(0.9, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );

        // Corrupt source injecting NaN, +Inf, -Inf, and -5.0.
        let mut bad = AudioFrame::silence(48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0);
        bad.planes[0][0] = f32::NAN;
        bad.planes[0][1] = f32::INFINITY;
        bad.planes[0][2] = f32::NEG_INFINITY;
        bad.planes[0][3] = -5.0;
        mixer.push_source_audio(corrupt, &bad);

        let tick = mixer.mix_tick();

        // Non-finite samples must be sanitized to 0.0; out-of-range finite sums clamped to [-1, 1].
        assert_eq!(tick.tracks[0].planes[0][0], 0.0);
        assert_eq!(tick.tracks[0].planes[0][1], 0.0);
        assert_eq!(tick.tracks[0].planes[0][2], 0.0);
        assert_eq!(tick.tracks[0].planes[0][3], -1.0);
        assert_eq!(tick.tracks[0].planes[0][4], 1.0);
        assert_eq!(tick.monitor_mix.planes[0][0], 0.0);
        assert_eq!(tick.monitor_mix.planes[0][4], 1.0);

        // Every output sample across all 6 tracks and monitor_mix must be finite and in [-1.0, 1.0].
        for track in &tick.tracks {
            for &s in track.planes.iter().flatten() {
                assert!(s.is_finite() && (-1.0..=1.0).contains(&s));
            }
        }
        for &s in tick.monitor_mix.planes.iter().flatten() {
            assert!(s.is_finite() && (-1.0..=1.0).contains(&s));
        }
    }

    #[test]
    fn mixer_resamples_44100_mono_into_48000_stereo() {
        let mut mixer = AudioMixer::new(AudioInfo {
            sample_rate: 48_000,
            speakers: SpeakerLayout::Stereo,
        });
        let mic = SourceId::new();
        mixer.register_source(mic, SourceMixerConfig::default());

        // Push 1024 samples of 44.1 kHz mono DC (0.6) -> produces > 1024 stereo samples at 48 kHz.
        let mono_44k = dc_frame(0.6, 44_100, SpeakerLayout::Mono, AUDIO_FRAME_SIZE, 0);
        mixer.push_source_audio(mic, &mono_44k);

        let tick = mixer.mix_tick();
        assert_eq!(tick.tracks[0].sample_rate, 48_000);
        assert_eq!(tick.tracks[0].layout, SpeakerLayout::Stereo);
        assert_eq!(tick.tracks[0].frames, AUDIO_FRAME_SIZE);
        for i in 0..AUDIO_FRAME_SIZE {
            assert!((tick.tracks[0].planes[0][i] - 0.6).abs() < 1e-4);
            assert!((tick.tracks[0].planes[1][i] - 0.6).abs() < 1e-4);
        }
    }

    #[test]
    fn volmeter_snapshots_update_through_mixer_and_decay_when_idle() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let src = SourceId::new();
        mixer.register_source(
            src,
            SourceMixerConfig {
                volume: 0.5,
                ..SourceMixerConfig::default()
            },
        );
        mixer.set_meter_settings(PeakMeterType::SamplePeak, MeterDecayRate::Fast);

        // Push stereo DC 0.5 with volume 0.5 -> input peak = -6.02 dB, post-fader peak = -12.04 dB.
        mixer.push_source_audio(
            src,
            &dc_frame(0.5, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );

        let snap = mixer.volmeter_snapshot(src).expect("registered source meter");
        assert_eq!(snap.channels.len(), 2);
        assert!((snap.channels[0].input_peak_db - mul_to_db(0.5)).abs() < 1e-3);
        assert!((snap.channels[0].peak_db - mul_to_db(0.25)).abs() < 1e-3);

        let all = mixer.all_volmeters();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, src);

        // Mix one tick, then advance idle meters past 0.5 s idle timeout -> levels reset to -inf.
        let _ = mixer.mix_tick();
        mixer.tick_idle_meters(0.6);
        let idle_snap = mixer.volmeter_snapshot(src).expect("registered source meter");
        assert_eq!(idle_snap.channels[0].peak_db, f32::NEG_INFINITY);
        assert_eq!(idle_snap.channels[0].magnitude_db, f32::NEG_INFINITY);

        // Removing the source drops its volmeter snapshot.
        mixer.remove_source(src);
        assert!(mixer.volmeter_snapshot(src).is_none());
    }

    #[test]
    fn timestamp_drift_smoothing_and_jump_reset() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let src = SourceId::new();
        mixer.register_source(src, SourceMixerConfig::default());

        let tick_dur_ns = audio_frames_to_ns(48_000, AUDIO_FRAME_SIZE);
        let t0 = 1_000_000_000_u64;

        // Frame 0 at t0 (0.25 DC).
        mixer.push_source_audio(
            src,
            &dc_frame(0.25, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t0),
        );
        // Frame 1 with +20 ms jitter (within 70 ms smoothing threshold) -> snapped seamlessly.
        mixer.push_source_audio(
            src,
            &dc_frame(
                0.5,
                48_000,
                SpeakerLayout::Stereo,
                AUDIO_FRAME_SIZE,
                t0 + tick_dur_ns + 20_000_000,
            ),
        );

        let first = mixer.mix_tick();
        let second = mixer.mix_tick();
        assert!((first.tracks[0].planes[0][0] - 0.25).abs() < 1e-5);
        assert!((second.tracks[0].planes[0][0] - 0.5).abs() < 1e-5);

        // Now push a stale frame followed by a > 2 s timestamp jump: stale buffer is flushed.
        let t_base = t0 + 2 * tick_dur_ns;
        mixer.push_source_audio(
            src,
            &dc_frame(0.1, 48_000, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t_base),
        );
        mixer.push_source_audio(
            src,
            &dc_frame(
                0.75,
                48_000,
                SpeakerLayout::Stereo,
                AUDIO_FRAME_SIZE,
                t_base + 3_000_000_000,
            ),
        );

        let after_jump = mixer.mix_tick();
        assert!((after_jump.tracks[0].planes[0][0] - 0.75).abs() < 1e-5);
    }

    #[test]
    fn wasapi_loopback_silence_gap_does_not_stack_extra_delay() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let game = SourceId::new();
        let mic = SourceId::new();
        // Route game to track 0 and mic to track 1 so we can inspect them independently.
        mixer.register_source(
            game,
            SourceMixerConfig {
                mixers_mask: 0b0000_0001,
                ..SourceMixerConfig::default()
            },
        );
        mixer.register_source(
            mic,
            SourceMixerConfig {
                mixers_mask: 0b0000_0010,
                ..SourceMixerConfig::default()
            },
        );

        let sr = 48_000_u32;
        let tick_dur_ns = audio_frames_to_ns(sr, AUDIO_FRAME_SIZE);
        let mut t = 1_000_000_000_u64;

        // Initial aligned packet on both game loopback and mic.
        mixer.push_source_audio(game, &dc_frame(0.4, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t));
        mixer.push_source_audio(mic, &dc_frame(0.2, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t));
        let first = mixer.mix_tick();
        assert!((first.tracks[0].planes[0][0] - 0.4).abs() < 1e-5);
        assert!((first.tracks[1].planes[0][0] - 0.2).abs() < 1e-5);

        // Simulate two WASAPI loopback quiet gaps (500 ms then 300 ms):
        // mic keeps streaming every quantum while game loopback delivers zero packets.
        for gap_ticks in [24_usize, 15_usize] {
            for _ in 0..gap_ticks {
                t += tick_dur_ns;
                mixer.push_source_audio(
                    mic,
                    &dc_frame(0.2, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t),
                );
                let silent_tick = mixer.mix_tick();
                assert_eq!(silent_tick.tracks[0].planes[0][0], 0.0);
                assert!((silent_tick.tracks[1].planes[0][0] - 0.2).abs() < 1e-5);
            }

            // Game plays a gunshot at the exact same timestamp as the mic:
            // it must appear IMMEDIATELY on the next mix_tick with zero stacked silence!
            t += tick_dur_ns;
            mixer.push_source_audio(
                game,
                &dc_frame(0.8, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t),
            );
            mixer.push_source_audio(
                mic,
                &dc_frame(0.3, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t),
            );
            let resumed = mixer.mix_tick();
            assert!(
                (resumed.tracks[0].planes[0][0] - 0.8).abs() < 1e-5,
                "game audio must not be delayed by silence after WASAPI loopback quiet gap, got {}",
                resumed.tracks[0].planes[0][0]
            );
            assert!((resumed.tracks[1].planes[0][0] - 0.3).abs() < 1e-5);
        }
    }

    #[test]
    fn burst_backlog_trims_back_to_low_latency_while_respecting_sync_offset() {
        let mut mixer = AudioMixer::new(AudioInfo::default());
        let game = SourceId::new();
        let delayed = SourceId::new();
        mixer.register_source(
            game,
            SourceMixerConfig {
                mixers_mask: 0b0000_0001,
                sync_offset_ms: 0,
                ..SourceMixerConfig::default()
            },
        );
        mixer.register_source(
            delayed,
            SourceMixerConfig {
                mixers_mask: 0b0000_0010,
                sync_offset_ms: 250,
                ..SourceMixerConfig::default()
            },
        );

        let sr = 48_000_u32;
        let tick_dur_ns = audio_frames_to_ns(sr, AUDIO_FRAME_SIZE);

        // Push a 14-quantum (~300 ms) burst of stale frames followed by a fresh marker (0.9).
        let mut t = 1_000_000_000_u64;
        for _ in 0..14 {
            mixer.push_source_audio(game, &dc_frame(0.1, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t));
            t += tick_dur_ns;
        }
        mixer.push_source_audio(game, &dc_frame(0.9, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, t));

        // First mix_tick drains 1 quantum and trims excess backlog down to LIVE_LATENCY_TARGET_FRAMES (2 quanta).
        let _ = mixer.mix_tick();
        // Within 2 more ticks the fresh 0.9 marker must play (never 14 ticks / 300 ms late).
        let _ = mixer.mix_tick();
        let third = mixer.mix_tick();
        assert!(
            (third.tracks[0].planes[0][0] - 0.9).abs() < 1e-5,
            "fresh audio after burst backlog should arrive within ~42 ms, got {}",
            third.tracks[0].planes[0][0]
        );

        // Meanwhile, an explicit +250 ms sync offset (12,000 samples ≈ 11.7 ticks) must be preserved.
        mixer.push_source_audio(
            delayed,
            &dc_frame(0.6, sr, SpeakerLayout::Stereo, AUDIO_FRAME_SIZE, 0),
        );
        for _ in 0..10 {
            let tick = mixer.mix_tick();
            assert_eq!(tick.tracks[1].planes[0][0], 0.0);
        }
        let mut saw_delayed = false;
        for _ in 0..4 {
            let tick = mixer.mix_tick();
            if tick.tracks[1].planes[0].iter().any(|&s| (s - 0.6).abs() < 1e-5) {
                saw_delayed = true;
                break;
            }
        }
        assert!(saw_delayed, "explicit +250 ms sync offset must still delay audio properly");
    }

    #[test]
    fn generate_sine_frame_is_phase_continuous() {
        let mut phase = 0.0_f32;
        let f1 = generate_sine_frame(440.0, 0.5, 48_000, SpeakerLayout::Stereo, 512, &mut phase, 0);
        let f2 = generate_sine_frame(
            440.0,
            0.5,
            48_000,
            SpeakerLayout::Stereo,
            512,
            &mut phase,
            audio_frames_to_ns(48_000, 512),
        );

        let mut phase_full = 0.0_f32;
        let full = generate_sine_frame(
            440.0,
            0.5,
            48_000,
            SpeakerLayout::Stereo,
            1024,
            &mut phase_full,
            0,
        );

        for i in 0..512 {
            assert!((f1.planes[0][i] - full.planes[0][i]).abs() < 1e-5);
            assert!((f2.planes[0][i] - full.planes[0][512 + i]).abs() < 1e-5);
            assert_eq!(f1.planes[0][i], f1.planes[1][i]);
        }
    }
}
