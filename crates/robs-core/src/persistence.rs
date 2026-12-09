//! Configuration models and atomic JSON/TOML persistence for profiles, global settings,
//! and scene collections.
//!
//! All disk writes go through temporary files synced to storage before replacing the
//! destination file, preserving the previous version as a `.bak` backup file.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::hotkeys::HotkeyRegistry;
use crate::ids::{SceneId, TransitionId};
use crate::scene::Scene;
use crate::source::{SourceRecord, TransitionRecord};
use crate::transform::SnapConfig;
use crate::types::{
    AccessibilityPreset, AdvancedRecType, AudioInfo, HotkeyFocusType, IpFamily, MeterDecayRate,
    PeakMeterType, ProcessPriority, ScaleType, SplitFileMode, UiDensity, VideoInfo,
};

/// Current schema version for serialized [`SceneCollection`] files.
pub const SCENE_COLLECTION_VERSION: u32 = 1;

/// Serde adapter for [`SnapConfig`] so [`UiConfig`] serializes seamlessly to JSON and TOML.
mod snap_config_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::transform::SnapConfig;

    #[derive(Serialize, Deserialize)]
    #[serde(default)]
    struct SnapConfigRepr {
        enabled: bool,
        distance_px: f32,
        snap_screen_edges: bool,
        snap_center: bool,
        snap_sources: bool,
        show_grid: bool,
        snap_grid: bool,
        grid_divisions: u32,
        angle_snap_deg: f32,
    }

    impl Default for SnapConfigRepr {
        fn default() -> Self {
            let def = SnapConfig::default();
            Self {
                enabled: def.enabled,
                distance_px: def.distance_px,
                snap_screen_edges: def.snap_screen_edges,
                snap_center: def.snap_center,
                snap_sources: def.snap_sources,
                show_grid: def.show_grid,
                snap_grid: def.snap_grid,
                grid_divisions: def.grid_divisions,
                angle_snap_deg: def.angle_snap_deg,
            }
        }
    }

    pub fn serialize<S: Serializer>(cfg: &SnapConfig, serializer: S) -> Result<S::Ok, S::Error> {
        let repr = SnapConfigRepr {
            enabled: cfg.enabled,
            distance_px: cfg.distance_px,
            snap_screen_edges: cfg.snap_screen_edges,
            snap_center: cfg.snap_center,
            snap_sources: cfg.snap_sources,
            show_grid: cfg.show_grid,
            snap_grid: cfg.snap_grid,
            grid_divisions: cfg.grid_divisions,
            angle_snap_deg: cfg.angle_snap_deg,
        };
        repr.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SnapConfig, D::Error> {
        let repr = SnapConfigRepr::deserialize(deserializer)?;
        Ok(SnapConfig {
            enabled: repr.enabled,
            distance_px: repr.distance_px,
            snap_screen_edges: repr.snap_screen_edges,
            snap_center: repr.snap_center,
            snap_sources: repr.snap_sources,
            show_grid: repr.show_grid,
            snap_grid: repr.snap_grid,
            grid_divisions: repr.grid_divisions.clamp(2, 32),
            angle_snap_deg: if repr.angle_snap_deg.is_finite() {
                repr.angle_snap_deg.clamp(0.0, 90.0)
            } else {
                15.0
            },
        })
    }
}

/// Output configuration complexity mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputMode {
    /// Simplified single-track streaming and recording configuration.
    #[default]
    Simple,
    /// Full multi-track encoder, muxer, and file-splitting configuration.
    Advanced,
}

/// Streaming service and ingest endpoint settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
    /// Streaming service name (e.g. `"Twitch"`, `"YouTube - RTMPS"`, `"Custom"`).
    pub service: String,
    /// Ingest server URL (e.g. `"rtmp://live.twitch.tv/app"`).
    pub server: String,
    /// Secret stream key or ingest token.
    pub stream_key: String,
    /// Transport protocol identifier (e.g. `"RTMP"`, `"RTMPS"`, `"SRT"`, `"WHIP"`).
    pub protocol: String,
    /// Ignore service-enforced bitrate/keyframe/encoder recommendations.
    pub ignore_service_recommendations: bool,
    /// Explicit custom ingest server URL when `service == "Custom"`.
    pub custom_server: String,
    /// Enable username/password authentication for RTMP/custom servers.
    pub use_auth: bool,
    /// Authentication username when [`Self::use_auth`] is enabled.
    pub auth_username: String,
    /// Authentication password when [`Self::use_auth`] is enabled.
    pub auth_password: String,
    /// Enable Twitch / ingest bandwidth test mode (does not go live).
    pub bandwidth_test: bool,
    /// Selected Twitch chat add-on integration (`"None"`, `"BTTV"`, `"FFZ"`, `"BTTV + FFZ"`).
    pub twitch_addon: String,
    /// Enable Enhanced Broadcasting / Multitrack Video encoding.
    pub multitrack_video_enabled: bool,
    /// Automatically choose maximum aggregate bitrate for Multitrack Video.
    pub multitrack_max_bitrate_auto: bool,
    /// Manual maximum aggregate bitrate in kbps for Multitrack Video.
    pub multitrack_max_bitrate_kbps: u32,
    /// Automatically choose maximum simultaneous video tracks for Multitrack Video.
    pub multitrack_max_tracks_auto: bool,
    /// Manual maximum number of simultaneous video tracks for Multitrack Video.
    pub multitrack_max_tracks: u32,
    /// Number of WHIP simulcast video layers (`1` = single layer).
    pub whip_simulcast_layers: u32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            service: "Custom".to_owned(),
            server: String::new(),
            stream_key: String::new(),
            protocol: "RTMP".to_owned(),
            ignore_service_recommendations: false,
            custom_server: String::new(),
            use_auth: false,
            auth_username: String::new(),
            auth_password: String::new(),
            bandwidth_test: false,
            twitch_addon: "None".to_owned(),
            multitrack_video_enabled: false,
            multitrack_max_bitrate_auto: true,
            multitrack_max_bitrate_kbps: 10_000,
            multitrack_max_tracks_auto: true,
            multitrack_max_tracks: 5,
            whip_simulcast_layers: 1,
        }
    }
}

/// Simple-mode streaming, recording, and replay buffer settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimpleOutputConfig {
    /// Target video bitrate in kilobits per second.
    pub video_bitrate_kbps: u32,
    /// Target audio bitrate in kilobits per second.
    pub audio_bitrate_kbps: u32,
    /// Selected video encoder identifier (e.g. `"x264"`, `"nvenc_h264"`).
    pub video_encoder: String,
    /// Selected audio encoder identifier (e.g. `"aac"`, `"opus"`).
    pub audio_encoder: String,
    /// Encoder speed/quality preset (e.g. `"veryfast"`, `"p5"`).
    pub encoder_preset: String,
    /// Directory where recorded media files are written.
    pub recording_path: String,
    /// Container format for recordings (e.g. `"hybrid_mp4"`, `"mkv"`, `"flv"`).
    pub recording_format: String,
    /// Quality preset label (e.g. `"Same as stream"`, `"High Quality"`).
    pub recording_quality: String,
    /// Whether the GOP-aligned replay buffer is enabled.
    pub replay_buffer_enabled: bool,
    /// Maximum duration retained in the replay buffer in seconds.
    pub replay_buffer_secs: u32,
    /// Maximum memory footprint for the replay buffer in megabytes.
    pub replay_buffer_max_mb: u32,
    /// Expose advanced encoder preset and custom option fields in Simple mode.
    pub use_advanced_encoder: bool,
    /// Custom space-separated encoder options passed to x264/encoder in Simple mode.
    pub custom_encoder_settings: String,
    /// Enable separate Twitch VOD audio track in Simple streaming mode.
    pub vod_track_enabled: bool,
    /// Replace spaces with underscores in automatically generated recording filenames.
    pub filename_without_space: bool,
    /// Recording video encoder override in Simple mode (e.g. `"Same as stream"`).
    pub rec_encoder: String,
    /// Recording audio encoder identifier in Simple mode (e.g. `"aac"`).
    pub rec_audio_encoder: String,
    /// 6-bit bitmask of audio tracks recorded in Simple mode (bit 0 = track 1).
    pub rec_tracks_mask: u8,
    /// Custom muxer key/value options for Simple mode recordings.
    pub custom_muxer_settings: String,
    /// Filename prefix prepended to saved Simple replay buffer clips.
    pub replay_buffer_prefix: String,
    /// Filename suffix appended to saved Simple replay buffer clips.
    pub replay_buffer_suffix: String,
}

impl Default for SimpleOutputConfig {
    fn default() -> Self {
        Self {
            video_bitrate_kbps: 6_000,
            audio_bitrate_kbps: 160,
            video_encoder: "x264".to_owned(),
            audio_encoder: "aac".to_owned(),
            encoder_preset: "veryfast".to_owned(),
            recording_path: String::new(),
            recording_format: "hybrid_mp4".to_owned(),
            recording_quality: "Same as stream".to_owned(),
            replay_buffer_enabled: false,
            replay_buffer_secs: 20,
            replay_buffer_max_mb: 512,
            use_advanced_encoder: false,
            custom_encoder_settings: String::new(),
            vod_track_enabled: false,
            filename_without_space: false,
            rec_encoder: "Same as stream".to_owned(),
            rec_audio_encoder: "aac".to_owned(),
            rec_tracks_mask: 1,
            custom_muxer_settings: String::new(),
            replay_buffer_prefix: "Replay".to_owned(),
            replay_buffer_suffix: String::new(),
        }
    }
}

/// Advanced-mode streaming, recording, multi-track audio, and replay buffer configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedOutputConfig {
    /// 1-based audio track index sent to the live stream (`1..=6`).
    pub stream_track: u8,
    /// 6-bit bitmask of audio tracks muxed into recordings (bit 0 = track 1).
    pub record_tracks_mask: u8,
    /// Per-track audio encoder bitrates in kilobits per second for tracks 1 through 6.
    pub track_bitrates: [u32; 6],
    /// User-defined labels for audio tracks 1 through 6.
    pub track_names: [String; 6],
    /// Directory where recorded media files are written.
    pub record_path: String,
    /// Recording container format (e.g. `"hybrid_mp4"`, `"mkv"`, `"mp4"`).
    pub record_format: String,
    /// Optional automatic file split interval in seconds.
    pub split_time_secs: Option<u32>,
    /// Optional automatic file split threshold in megabytes.
    pub split_size_mb: Option<u64>,

    // --- Streaming sub-tab ---
    /// Video encoder identifier for Advanced streaming (e.g. `"obs_x264"`).
    pub video_encoder: String,
    /// Audio encoder identifier for Advanced streaming (e.g. `"ffmpeg_aac"`).
    pub audio_encoder: String,
    /// Enforce streaming service encoder settings (bitrate / keyframe limits).
    pub apply_service_settings: bool,
    /// 6-bit bitmask of audio tracks enabled for multi-track streaming.
    pub stream_multi_tracks_mask: u8,
    /// Enable separate VOD audio track for Advanced streaming.
    pub vod_track_enabled: bool,
    /// 1-based audio track index used for the separate VOD track (`1..=6`).
    pub vod_track: u8,
    /// Enable encoder-level output rescaling for Advanced streaming.
    pub rescale_enabled: bool,
    /// Scaling filter used when [`Self::rescale_enabled`] is active.
    pub rescale_filter: ScaleType,
    /// Target width in pixels when streaming rescale is enabled.
    pub rescale_width: u32,
    /// Target height in pixels when streaming rescale is enabled.
    pub rescale_height: u32,
    /// Streaming video encoder rate control mode (e.g. `"CBR"`, `"VBR"`, `"CQP"`, `"CRF"`, `"Lossless"`).
    pub rate_control: String,
    /// Streaming video target bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Streaming VBR maximum bitrate in kilobits per second.
    pub max_bitrate_kbps: u32,
    /// Streaming constant quantization parameter (CQP / CRF) level (`0..=51`).
    pub cq_level: u32,
    /// Override the encoder VBV buffer size with [`Self::bufsize_kbps`].
    pub use_custom_bufsize: bool,
    /// Custom VBV buffer size in kilobits per second.
    pub bufsize_kbps: u32,
    /// Streaming keyframe interval in seconds (`0` = auto).
    pub keyint_sec: u32,
    /// Streaming video encoder preset (e.g. `"veryfast"`, `"p5"`).
    pub preset: String,
    /// Streaming video codec profile (e.g. `"high"`, `"main"`, `"baseline"`).
    pub profile: String,
    /// Streaming video encoder tuning option (e.g. `"(None)"`, `"hq"`, `"ll"`, `"ull"`).
    pub tune: String,
    /// Streaming hardware encoder multipass mode (`"disabled"`, `"qres"`, `"fullres"`).
    pub multipass: String,
    /// Enable hardware encoder look-ahead for streaming.
    pub lookahead: bool,
    /// Enable Adaptive Quantization / Psycho Visual Tuning for streaming.
    pub psycho_aq: bool,
    /// Target GPU adapter index (`0..=7`) for hardware streaming encoding.
    pub gpu_index: u32,
    /// Maximum consecutive B-frames (`0..=4`) for streaming encoding.
    pub max_b_frames: u32,
    /// Custom x264 / video encoder options string for streaming.
    pub custom_x264_opts: String,

    // --- Recording sub-tab ---
    /// Advanced recording backend type (`Standard` or `CustomFfmpeg`).
    pub rec_type: AdvancedRecType,
    /// Replace spaces with underscores in automatically generated recording filenames.
    pub filename_without_space: bool,
    /// Recording video encoder identifier (e.g. `"Use stream encoder"`, `"jim_hevc_nvenc"`).
    pub rec_video_encoder: String,
    /// Recording audio encoder identifier (e.g. `"ffmpeg_aac"`).
    pub rec_audio_encoder: String,
    /// Enable encoder-level rescaling for Advanced recordings.
    pub rec_rescale_enabled: bool,
    /// Scaling filter used when [`Self::rec_rescale_enabled`] is active.
    pub rec_rescale_filter: ScaleType,
    /// Target width in pixels when recording rescale is enabled.
    pub rec_rescale_width: u32,
    /// Target height in pixels when recording rescale is enabled.
    pub rec_rescale_height: u32,
    /// Recording video encoder rate control mode (e.g. `"CQP"`, `"CBR"`, `"VBR"`, `"Lossless"`).
    pub rec_rate_control: String,
    /// Recording target bitrate in kilobits per second.
    pub rec_bitrate_kbps: u32,
    /// Recording VBR maximum bitrate in kilobits per second.
    pub rec_max_bitrate_kbps: u32,
    /// Constant quantization parameter (CQP / CRF) level for recordings.
    pub rec_cq_level: u32,
    /// Recording keyframe interval in seconds (`0` = auto).
    pub rec_keyint_sec: u32,
    /// Recording video encoder preset (e.g. `"p1"`, `"p5"`, `"veryfast"`).
    pub rec_preset: String,
    /// Recording video codec profile (e.g. `"high"`, `"main"`, `"main10"`).
    pub rec_profile: String,
    /// Recording video encoder tuning mode (e.g. `"hq"`, `"ll"`, `"ull"`).
    pub rec_tune: String,
    /// Recording hardware encoder multipass mode (`"disabled"`, `"qres"`, `"fullres"`).
    pub rec_multipass: String,
    /// Enable hardware encoder look-ahead for recordings.
    pub rec_lookahead: bool,
    /// Enable Adaptive Quantization / Psycho Visual Tuning for recordings.
    pub rec_psycho_aq: bool,
    /// Target GPU adapter index (`0..=7`) for hardware recording encoding.
    pub rec_gpu_index: u32,
    /// Maximum consecutive B-frames (`0..=4`) for recording encoding.
    pub rec_max_b_frames: u32,
    /// Custom video encoder options string for Advanced recordings.
    pub rec_custom_opts: String,
    /// Custom muxer settings passed to the recording container muxer.
    pub custom_muxer_settings: String,
    /// Enable automatic recording file splitting.
    pub split_enabled: bool,
    /// Trigger mode used when automatic file splitting is enabled.
    pub split_mode: SplitFileMode,
    /// Filename formatting template (OBS date/time tokens, e.g. `"%CCYY-%MM-%DD %hh-%mm-%ss"`).
    pub filename_formatting: String,
    /// Overwrite an existing recording file if the formatted filename already exists.
    pub overwrite_if_exists: bool,
    /// Automatically remux recordings (e.g. MKV/FLV) to MP4 upon stopping.
    pub auto_remux_mp4: bool,
    /// Whether Custom FFmpeg mode outputs to a local file (`true`) or network URL (`false`).
    pub ffmpeg_output_to_file: bool,
    /// Destination path or URL for Custom FFmpeg output mode.
    pub ffmpeg_url: String,
    /// Container format name for Custom FFmpeg output mode (e.g. `"mp4"`).
    pub ffmpeg_format: String,
    /// Video encoder name for Custom FFmpeg output mode (empty = container default).
    pub ffmpeg_video_encoder: String,
    /// Audio encoder name for Custom FFmpeg output mode (empty = container default).
    pub ffmpeg_audio_encoder: String,
    /// Keyframe interval in frames for Custom FFmpeg output mode.
    pub ffmpeg_gop_size: u32,
    /// Video bitrate in kbps for Custom FFmpeg output mode.
    pub ffmpeg_video_bitrate_kbps: u32,
    /// Audio bitrate in kbps for Custom FFmpeg output mode.
    pub ffmpeg_audio_bitrate_kbps: u32,
    /// Custom video encoder settings string for Custom FFmpeg output mode.
    pub ffmpeg_video_encoder_settings: String,
    /// Custom audio encoder settings string for Custom FFmpeg output mode.
    pub ffmpeg_audio_encoder_settings: String,
    /// Enable output rescaling in Custom FFmpeg mode.
    pub ffmpeg_rescale_enabled: bool,
    /// Target width in pixels when Custom FFmpeg rescaling is enabled.
    pub ffmpeg_rescale_width: u32,
    /// Target height in pixels when Custom FFmpeg rescaling is enabled.
    pub ffmpeg_rescale_height: u32,

    // --- Replay Buffer sub-tab ---
    /// Enable the replay buffer in Advanced output mode.
    pub replay_buffer_enabled: bool,
    /// Maximum replay buffer duration in seconds in Advanced output mode.
    pub replay_buffer_secs: u32,
    /// Maximum replay buffer memory in megabytes in Advanced output mode.
    pub replay_buffer_max_mb: u32,
    /// Filename prefix prepended to saved Advanced replay buffer clips.
    pub replay_buffer_prefix: String,
    /// Filename suffix appended to saved Advanced replay buffer clips.
    pub replay_buffer_suffix: String,
}

impl Default for AdvancedOutputConfig {
    fn default() -> Self {
        Self {
            stream_track: 1,
            record_tracks_mask: 0b0000_0001,
            track_bitrates: [160; 6],
            track_names: [
                "Track 1".to_owned(),
                "Track 2".to_owned(),
                "Track 3".to_owned(),
                "Track 4".to_owned(),
                "Track 5".to_owned(),
                "Track 6".to_owned(),
            ],
            record_path: String::new(),
            record_format: "hybrid_mp4".to_owned(),
            split_time_secs: None,
            split_size_mb: None,
            video_encoder: "obs_x264".to_owned(),
            audio_encoder: "ffmpeg_aac".to_owned(),
            apply_service_settings: true,
            stream_multi_tracks_mask: 1,
            vod_track_enabled: false,
            vod_track: 2,
            rescale_enabled: false,
            rescale_filter: ScaleType::Bicubic,
            rescale_width: 1920,
            rescale_height: 1080,
            rate_control: "CBR".to_owned(),
            bitrate_kbps: 6_000,
            max_bitrate_kbps: 9_000,
            cq_level: 20,
            use_custom_bufsize: false,
            bufsize_kbps: 6_000,
            keyint_sec: 2,
            preset: "veryfast".to_owned(),
            profile: "high".to_owned(),
            tune: "(None)".to_owned(),
            multipass: "qres".to_owned(),
            lookahead: false,
            psycho_aq: true,
            gpu_index: 0,
            max_b_frames: 2,
            custom_x264_opts: String::new(),
            rec_type: AdvancedRecType::Standard,
            filename_without_space: false,
            rec_video_encoder: "Use stream encoder".to_owned(),
            rec_audio_encoder: "ffmpeg_aac".to_owned(),
            rec_rescale_enabled: false,
            rec_rescale_filter: ScaleType::Bicubic,
            rec_rescale_width: 1920,
            rec_rescale_height: 1080,
            rec_rate_control: "CQP".to_owned(),
            rec_bitrate_kbps: 16_000,
            rec_max_bitrate_kbps: 24_000,
            rec_cq_level: 20,
            rec_keyint_sec: 0,
            rec_preset: "p5".to_owned(),
            rec_profile: "high".to_owned(),
            rec_tune: "hq".to_owned(),
            rec_multipass: "qres".to_owned(),
            rec_lookahead: false,
            rec_psycho_aq: true,
            rec_gpu_index: 0,
            rec_max_b_frames: 2,
            rec_custom_opts: String::new(),
            custom_muxer_settings: String::new(),
            split_enabled: false,
            split_mode: SplitFileMode::Time,
            filename_formatting: "%CCYY-%MM-%DD %hh-%mm-%ss".to_owned(),
            overwrite_if_exists: false,
            auto_remux_mp4: false,
            ffmpeg_output_to_file: true,
            ffmpeg_url: String::new(),
            ffmpeg_format: "mp4".to_owned(),
            ffmpeg_video_encoder: String::new(),
            ffmpeg_audio_encoder: String::new(),
            ffmpeg_gop_size: 250,
            ffmpeg_video_bitrate_kbps: 2_500,
            ffmpeg_audio_bitrate_kbps: 160,
            ffmpeg_video_encoder_settings: String::new(),
            ffmpeg_audio_encoder_settings: String::new(),
            ffmpeg_rescale_enabled: false,
            ffmpeg_rescale_width: 1920,
            ffmpeg_rescale_height: 1080,
            replay_buffer_enabled: false,
            replay_buffer_secs: 20,
            replay_buffer_max_mb: 512,
            replay_buffer_prefix: "Replay".to_owned(),
            replay_buffer_suffix: String::new(),
        }
    }
}

/// Global audio devices, meter ballistics, and monitoring routing for a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioDeviceConfig {
    /// Global Desktop Audio device 1 identifier (`"default"` or `"disabled"`).
    pub desktop_audio_1: String,
    /// Global Desktop Audio device 2 identifier (`"disabled"` by default).
    pub desktop_audio_2: String,
    /// Global Mic/Auxiliary Audio device 1 identifier (`"default"` by default).
    pub mic_aux_1: String,
    /// Global Mic/Auxiliary Audio device 2 identifier (`"disabled"` by default).
    pub mic_aux_2: String,
    /// Global Mic/Auxiliary Audio device 3 identifier (`"disabled"` by default).
    pub mic_aux_3: String,
    /// Global Mic/Auxiliary Audio device 4 identifier (`"disabled"` by default).
    pub mic_aux_4: String,
    /// Decay rate applied to Audio Mixer peak meters.
    pub meter_decay_rate: MeterDecayRate,
    /// Peak measurement algorithm used by Audio Mixer meters.
    pub peak_meter_type: PeakMeterType,
    /// System device identifier for audio monitoring playback.
    pub monitoring_device_id: String,
    /// Human-readable name of the selected audio monitoring device.
    pub monitoring_device_name: String,
    /// Disable Windows automatic communications audio ducking while Studio is running.
    pub disable_audio_ducking: bool,
    /// Enable low-latency audio buffering mode (reduces monitoring/mix delay).
    pub low_latency_buffering: bool,
}

impl Default for AudioDeviceConfig {
    fn default() -> Self {
        Self {
            desktop_audio_1: "default".to_owned(),
            desktop_audio_2: "disabled".to_owned(),
            mic_aux_1: "default".to_owned(),
            mic_aux_2: "disabled".to_owned(),
            mic_aux_3: "disabled".to_owned(),
            mic_aux_4: "disabled".to_owned(),
            meter_decay_rate: MeterDecayRate::Fast,
            peak_meter_type: PeakMeterType::SamplePeak,
            monitoring_device_id: "default".to_owned(),
            monitoring_device_name: "Default".to_owned(),
            disable_audio_ducking: true,
            low_latency_buffering: false,
        }
    }
}

/// Network transport, reconnect, delay, and congestion control configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// Automatically attempt to reconnect after an unexpected stream drop.
    pub auto_reconnect: bool,
    /// Base delay before retrying a dropped connection in seconds.
    pub reconnect_retry_delay_secs: u32,
    /// Maximum number of consecutive reconnection attempts.
    pub reconnect_max_retries: u32,
    /// Enable an artificial broadcast delay buffer before sending packets.
    pub stream_delay_enabled: bool,
    /// Artificial stream delay duration in seconds when enabled.
    pub stream_delay_secs: u32,
    /// Preserve the stream delay cutoff point across automatic reconnections.
    pub stream_delay_preserve: bool,
    /// Dynamically adjust video bitrate to mitigate network congestion.
    pub dynamic_bitrate: bool,
    /// Enable low-latency socket buffering / pacing optimizations.
    pub low_latency_mode: bool,
    /// Local network interface IP address to bind outbound streaming sockets (`"default"` = OS default).
    pub bind_ip: String,
    /// IP protocol family preference (`Both`, `Ipv4Only`, or `Ipv6Only`).
    pub ip_family: IpFamily,
    /// Enable the OBS network optimizations / new socket loop pacing engine.
    pub new_socket_loop_enabled: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            reconnect_retry_delay_secs: 2,
            reconnect_max_retries: 25,
            stream_delay_enabled: false,
            stream_delay_secs: 20,
            stream_delay_preserve: true,
            dynamic_bitrate: false,
            low_latency_mode: false,
            bind_ip: "default".to_owned(),
            ip_family: IpFamily::Both,
            new_socket_loop_enabled: false,
        }
    }
}

/// Dock region around the central Preview viewport, mirroring Qt/OBS `QMainWindow` dock areas.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DockAreaPosition {
    /// Left vertical dock column beside the preview canvas.
    Left,
    /// Right vertical dock column beside the preview canvas.
    Right,
    /// Top horizontal dock strip above the preview canvas.
    Top,
    /// Bottom horizontal dock strip below the preview canvas (OBS default).
    #[default]
    Bottom,
    /// Detached / hidden floating dock.
    Floating,
}

/// Persisted placement for a single OBS/ROBS Studio dock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockPlacement {
    /// Canonical dock key (`"scenes"`, `"sources"`, `"mixer"`, `"transitions"`, `"controls"`, `"stats"`).
    pub kind: String,
    /// Dock area where this dock is anchored.
    pub area: DockAreaPosition,
    /// Whether the dock is currently visible.
    pub visible: bool,
    /// Relative order along the dock area's primary axis (lower comes first: left-to-right or top-to-bottom).
    pub order: usize,
    /// Relative pixel size hint along the dock area's primary axis (used as flex weight).
    pub size_px: f32,
}

/// Complete multi-area Studio dock layout persisted in `global.toml` and migrated from OBS `DockState`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockLayoutConfig {
    /// Width (px) of the left dock area when it holds visible docks.
    pub left_width: f32,
    /// Width (px) of the right dock area when it holds visible docks.
    pub right_width: f32,
    /// Height (px) of the top dock area when it holds visible docks.
    pub top_height: f32,
    /// Height (px) of the bottom dock area when it holds visible docks.
    pub bottom_height: f32,
    /// Ordered dock placements across all areas. Empty means use default OBS bottom row layout.
    pub placements: Vec<DockPlacement>,
}

impl Default for DockLayoutConfig {
    fn default() -> Self {
        Self {
            left_width: 280.0,
            right_width: 280.0,
            top_height: 200.0,
            bottom_height: 260.0,
            placements: Vec::new(),
        }
    }
}

/// Studio frontend layout, preview overlays, and usability preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Whether dual-viewport Studio Mode (Preview + Program) is enabled.
    pub studio_mode: bool,
    /// Arrange Studio Mode Preview and Program viewports vertically instead of side-by-side.
    pub studio_portrait_layout: bool,
    /// Draw broadcast title-safe / action-safe margin overlays on the preview canvas.
    pub show_safe_areas: bool,
    /// Draw pixel-distance spacing helpers while dragging items.
    pub show_spacing_helpers: bool,
    /// Edge and center snapping configuration for the preview canvas.
    #[serde(with = "snap_config_serde")]
    pub snap: SnapConfig,
    /// Lock preview canvas interactions to prevent accidental item movement.
    pub preview_locked: bool,
    /// Lock dock tabs and splitters to prevent layout changes.
    pub docks_locked: bool,
    /// Display audio mixer channels in vertical fader layout instead of horizontal.
    pub mixer_vertical: bool,
    /// Display scenes in a multi-column grid instead of a vertical list.
    pub scenes_grid_mode: bool,
    /// Show source type icons next to items in the Sources dock.
    pub show_source_icons: bool,
    /// Show the quick-action context bar below the preview viewport.
    pub show_context_bar: bool,
    /// Show the bottom status bar with live telemetry metrics.
    pub show_status_bar: bool,
    /// UI font scaling multiplier (`1.0` = 100%).
    pub font_scale: f32,
    /// Persisted multi-area Studio dock layout (dock positions, visibility, ordering, and sizes).
    #[serde(default)]
    pub dock_layout: DockLayoutConfig,
    /// Active UI theme family name (e.g. `"Yami"`).
    pub theme: String,
    /// Active UI theme variant (e.g. `"Default"`, `"Grey"`, `"Light"`, `"Rachni"`).
    pub theme_variant: String,
    /// UI spacing and control padding density.
    pub density: UiDensity,
    /// Show bottom action toolbars inside dock panels (Scenes/Sources/Mixer).
    pub show_dock_toolbars: bool,
    /// Extend left/right side docks to full vertical height alongside top/bottom docks.
    pub side_docks: bool,
    /// Enable rendering of the central preview viewport.
    pub preview_enabled: bool,
    /// User-defined custom browser dock panels as `(title, url)` pairs.
    pub custom_browser_docks: Vec<(String, String)>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            studio_mode: false,
            studio_portrait_layout: false,
            show_safe_areas: false,
            show_spacing_helpers: false,
            snap: SnapConfig::default(),
            preview_locked: false,
            docks_locked: false,
            mixer_vertical: false,
            scenes_grid_mode: false,
            show_source_icons: true,
            show_context_bar: true,
            show_status_bar: true,
            font_scale: 1.0,
            dock_layout: DockLayoutConfig::default(),
            theme: "Yami".to_owned(),
            theme_variant: "Default".to_owned(),
            density: UiDensity::Normal,
            show_dock_toolbars: true,
            side_docks: false,
            preview_enabled: true,
            custom_browser_docks: Vec::new(),
        }
    }
}

/// Accessibility color override configuration for preview selection and audio mixer meters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessibilityConfig {
    /// Apply custom or color-blind accessibility color overrides instead of theme defaults.
    pub override_colors: bool,
    /// Active accessibility color preset (`Default`, `ColorBlind`, or `Custom`).
    pub preset: AccessibilityPreset,
    /// Preview selection bounding-box border RGB color (OBS Yami default `#FF0000`).
    pub select_red: [u8; 3],
    /// Preview crop-edge indicator RGB color (OBS Yami default `#00FF00`).
    pub select_green: [u8; 3],
    /// Preview hover highlight RGB color (OBS Yami default `#007FFF`).
    pub select_blue: [u8; 3],
    /// Audio mixer nominal-band inactive background RGB color (OBS Yami default `#17641E`).
    pub mixer_green: [u8; 3],
    /// Audio mixer warning-band inactive background RGB color (OBS Yami default `#6E520D`).
    pub mixer_yellow: [u8; 3],
    /// Audio mixer clipping-band inactive background RGB color (OBS Yami default `#7D1224`).
    pub mixer_red: [u8; 3],
    /// Audio mixer nominal-band active foreground RGB color (OBS Yami default `#37D247`).
    pub mixer_green_active: [u8; 3],
    /// Audio mixer warning-band active foreground RGB color (OBS Yami default `#E5AF24`).
    pub mixer_yellow_active: [u8; 3],
    /// Audio mixer clipping-band active foreground RGB color (OBS Yami default `#E33B57`).
    pub mixer_red_active: [u8; 3],
}

impl Default for AccessibilityConfig {
    fn default() -> Self {
        Self {
            override_colors: false,
            preset: AccessibilityPreset::Default,
            select_red: [0xFF, 0x00, 0x00],
            select_green: [0x00, 0xFF, 0x00],
            select_blue: [0x00, 0x7F, 0xFF],
            mixer_green: [0x17, 0x64, 0x1E],
            mixer_yellow: [0x6E, 0x52, 0x0D],
            mixer_red: [0x7D, 0x12, 0x24],
            mixer_green_active: [0x37, 0xD2, 0x47],
            mixer_yellow_active: [0xE5, 0xAF, 0x24],
            mixer_red_active: [0xE3, 0x3B, 0x57],
        }
    }
}

impl AccessibilityConfig {
    /// Returns the OBS Studio color-blind-friendly accessibility color preset.
    #[must_use]
    pub fn color_blind_preset() -> Self {
        Self {
            override_colors: true,
            preset: AccessibilityPreset::ColorBlind,
            select_red: [0xFF, 0x80, 0x00],
            select_green: [0x00, 0xB8, 0xFF],
            select_blue: [0xCC, 0x79, 0xA7],
            mixer_green: [0x16, 0x4C, 0x6E],
            mixer_yellow: [0x7A, 0x5B, 0x10],
            mixer_red: [0x7A, 0x24, 0x52],
            mixer_green_active: [0x38, 0xA6, 0xEA],
            mixer_yellow_active: [0xF0, 0xC4, 0x28],
            mixer_red_active: [0xE6, 0x55, 0x9D],
        }
    }
}

/// Built-in OBS WebSocket v5 remote-control server settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSocketConfig {
    /// Enable the embedded WebSocket v5 server.
    pub enabled: bool,
    /// Local network interface address to bind (e.g. `"127.0.0.1"` or `"0.0.0.0"`).
    pub bind_address: String,
    /// TCP listening port (OBS WebSocket v5 default is `4455`).
    pub port: u16,
    /// Require SHA-256 challenge/salt authentication before accepting requests.
    pub auth_enabled: bool,
    /// Shared secret password used for WebSocket authentication.
    pub password: String,
}

impl Default for WebSocketConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_address: "127.0.0.1".to_owned(),
            port: 4455,
            auth_enabled: true,
            password: String::new(),
        }
    }
}

/// Complete profile configuration (video/audio/output/network/hotkeys/WebSocket).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    /// User-visible name of this profile.
    pub name: String,
    /// Base/output video resolution, frame rate, scaling, and color settings.
    pub video: VideoInfo,
    /// Global audio sample rate and speaker channel layout.
    pub audio: AudioInfo,
    /// Global audio capture/monitoring device routing and meter ballistics.
    #[serde(default)]
    pub audio_devices: AudioDeviceConfig,
    /// Whether simple or advanced output settings are active.
    pub output_mode: OutputMode,
    /// Streaming service and ingest credentials.
    pub stream: StreamConfig,
    /// Simple-mode output settings.
    pub simple_output: SimpleOutputConfig,
    /// Advanced-mode multi-track output settings.
    pub advanced_output: AdvancedOutputConfig,
    /// Network reconnect, delay, and dynamic bitrate settings.
    pub network: NetworkConfig,
    /// Registered hotkey bindings for this profile.
    pub hotkeys: HotkeyRegistry,
    /// Embedded WebSocket server settings.
    pub websocket: WebSocketConfig,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            name: "Untitled".to_owned(),
            video: VideoInfo::default(),
            audio: AudioInfo::default(),
            audio_devices: AudioDeviceConfig::default(),
            output_mode: OutputMode::Simple,
            stream: StreamConfig::default(),
            simple_output: SimpleOutputConfig::default(),
            advanced_output: AdvancedOutputConfig::default(),
            network: NetworkConfig::default(),
            hotkeys: HotkeyRegistry::default(),
            websocket: WebSocketConfig::default(),
        }
    }
}

/// Application-wide configuration shared across profiles and scene collections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalConfig {
    /// Name of the currently selected [`ProfileConfig`].
    pub active_profile: String,
    /// Name of the currently selected [`SceneCollection`].
    pub active_collection: String,
    /// User interface layout and preview preferences.
    pub ui: UiConfig,
    /// Prompt for confirmation before exiting while outputs are active.
    pub confirm_on_exit: bool,
    /// Prompt for confirmation before starting a live stream.
    pub confirm_stream_start: bool,
    /// Prompt for confirmation before stopping a live stream.
    pub confirm_stream_stop: bool,
    /// Prompt for confirmation before stopping a recording.
    pub confirm_record_stop: bool,
    /// Display locale / UI language tag (e.g. `"en-US"`).
    pub language: String,
    /// Automatically open the Stats dialog window on application startup.
    pub open_stats_on_startup: bool,
    /// Exclude Studio windows from desktop/window screen capture (`SetWindowDisplayAffinity`).
    pub hide_obs_from_capture: bool,
    /// Update release channel (`"stable"`, `"beta"`, `"rc"`).
    pub update_branch: String,
    /// Automatically check for application updates on launch.
    pub enable_auto_updates: bool,
    /// Automatically start local recording whenever a live stream starts.
    pub record_when_streaming: bool,
    /// Keep recording running after the live stream stops when [`Self::record_when_streaming`] is enabled.
    pub keep_recording_when_stream_stops: bool,
    /// Automatically start the replay buffer whenever a live stream starts.
    pub replay_buffer_while_streaming: bool,
    /// Keep the replay buffer running after the live stream stops.
    pub keep_replay_buffer_stream_stops: bool,
    /// Hide the mouse cursor over fullscreen/windowed projectors.
    pub hide_projector_cursor: bool,
    /// Keep projector windows always on top of other windows.
    pub projector_always_on_top: bool,
    /// Persist open projector windows and restore them on next launch.
    pub save_projectors: bool,
    /// Close any existing matching projector when opening a new projector.
    pub close_existing_projectors: bool,
    /// Show the Studio icon in the OS system tray / notification area.
    pub sys_tray_enabled: bool,
    /// Start minimized to the system tray on application launch.
    pub sys_tray_when_started: bool,
    /// Minimize to the system tray instead of the taskbar when minimized.
    pub sys_tray_minimize_to_tray: bool,
    /// Hide source overflow areas outside the preview canvas bounds.
    pub overflow_hidden: bool,
    /// Always render overflow indicators for sources extending past the canvas bounds.
    pub overflow_always_visible: bool,
    /// Show overflow even when the overflowing source is not currently selected.
    pub overflow_selection_hidden: bool,
    /// Automatically search known locations for third-party scene collections on import.
    pub automatic_collection_search: bool,
    /// Trigger a Studio Mode transition when double-clicking a scene in the Scenes dock.
    pub transition_on_double_click: bool,
    /// Display `"Preview"` and `"Program"` header labels in Studio Mode.
    pub studio_mode_labels: bool,
    /// Swap Preview and Program scenes after executing a Studio Mode transition.
    pub studio_swap_scenes: bool,
    /// Allow clicking a scene cell inside Multiview to switch directly to that scene.
    pub multiview_mouse_switch: bool,
    /// Draw scene name labels inside Multiview cells.
    pub multiview_draw_names: bool,
    /// Draw safe-area guidelines inside the Multiview program/preview cells.
    pub multiview_draw_areas: bool,
    /// Multiview grid layout preset index (`0..=9`, matching OBS Studio layouts).
    pub multiview_layout: u32,
    /// Operating-system process scheduling priority class.
    pub process_priority: ProcessPriority,
    /// Enable GPU hardware acceleration for embedded browser sources.
    pub browser_hw_accel: bool,
    /// Focus behavior controlling when global hotkeys are active.
    pub hotkey_focus_type: HotkeyFocusType,
    /// Keep the main Studio window always on top of other desktop windows.
    pub always_on_top: bool,
    /// Accessibility color override preset and RGB palette.
    pub accessibility: AccessibilityConfig,
    /// Optional: automatically compress saved Replay Buffer clips to fit under [`Self::clip_compress_target_mb`].
    pub auto_compress_replay_clips: bool,
    /// Preferred target maximum file size in MB for the Clip Compressor tool (default `20` MB).
    pub clip_compress_target_mb: u32,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            active_profile: "Untitled".to_owned(),
            active_collection: "Untitled".to_owned(),
            ui: UiConfig::default(),
            confirm_on_exit: true,
            confirm_stream_start: false,
            confirm_stream_stop: false,
            confirm_record_stop: false,
            language: "en-US".to_owned(),
            open_stats_on_startup: false,
            hide_obs_from_capture: false,
            update_branch: "stable".to_owned(),
            enable_auto_updates: true,
            record_when_streaming: false,
            keep_recording_when_stream_stops: false,
            replay_buffer_while_streaming: false,
            keep_replay_buffer_stream_stops: false,
            hide_projector_cursor: false,
            projector_always_on_top: false,
            save_projectors: false,
            close_existing_projectors: false,
            sys_tray_enabled: true,
            sys_tray_when_started: false,
            sys_tray_minimize_to_tray: false,
            overflow_hidden: false,
            overflow_always_visible: false,
            overflow_selection_hidden: false,
            automatic_collection_search: true,
            transition_on_double_click: false,
            studio_mode_labels: true,
            studio_swap_scenes: true,
            multiview_mouse_switch: true,
            multiview_draw_names: true,
            multiview_draw_areas: true,
            multiview_layout: 0,
            process_priority: ProcessPriority::Normal,
            browser_hw_accel: true,
            hotkey_focus_type: HotkeyFocusType::NeverDisable,
            always_on_top: false,
            accessibility: AccessibilityConfig::default(),
            auto_compress_replay_clips: false,
            clip_compress_target_mb: 20,
        }
    }
}

/// Complete serializable scene collection containing scenes, sources, transitions, and module data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneCollection {
    /// Schema format version (currently [`SCENE_COLLECTION_VERSION`]).
    pub version: u32,
    /// User-visible name of this scene collection.
    pub name: String,
    /// Nominal base canvas resolution `(width, height)` in pixels.
    pub resolution: (u32, u32),
    /// Ordered list of scenes in this collection.
    pub scenes: Vec<Scene>,
    /// Shared pool of sources referenced by scene items.
    pub sources: Vec<SourceRecord>,
    /// Available scene transition presets.
    pub transitions: Vec<TransitionRecord>,
    /// Currently live (Program) scene identifier.
    pub current_scene: Option<SceneId>,
    /// Currently selected Preview scene identifier (used in Studio Mode).
    pub current_preview_scene: Option<SceneId>,
    /// Currently selected default transition preset identifier.
    pub current_transition: Option<TransitionId>,
    /// Default transition duration in milliseconds.
    pub transition_duration_ms: u32,
    /// Extensible per-plugin / per-module JSON metadata storage.
    pub modules: serde_json::Map<String, serde_json::Value>,
}

impl Default for SceneCollection {
    fn default() -> Self {
        Self {
            version: SCENE_COLLECTION_VERSION,
            name: "Untitled".to_owned(),
            resolution: (1920, 1080),
            scenes: Vec::new(),
            sources: Vec::new(),
            transitions: Vec::new(),
            current_scene: None,
            current_preview_scene: None,
            current_transition: None,
            transition_duration_ms: 300,
            modules: serde_json::Map::new(),
        }
    }
}

/// Appends an additional suffix (e.g. `".tmp"` or `".bak"`) to a file path without
/// replacing its existing extension.
fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

/// Writes `bytes` atomically to `path` via a `.tmp` staging file and `.bak` backup of any
/// existing file at `path`.
fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let tmp_path = append_suffix(path, ".tmp");
    let bak_path = append_suffix(path, ".bak");

    {
        let mut tmp_file = File::create(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
    }

    let had_existing = path.exists();
    if had_existing {
        if bak_path.exists() {
            fs::remove_file(&bak_path)?;
        }
        fs::rename(path, &bak_path)?;
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        if had_existing && bak_path.exists() && !path.exists() {
            let _ = fs::rename(&bak_path, path);
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Serializes `value` as pretty-printed JSON and writes it atomically to `path`.
///
/// Writes to `<path>.tmp`, flushes with `sync_all`, moves any existing file at `path` to
/// `<path>.bak`, and renames `<path>.tmp` into place.
///
/// # Errors
///
/// Returns [`crate::error::RobsError::Json`] if serialization fails, or
/// [`crate::error::RobsError::Io`] if filesystem operations fail.
pub fn save_json_atomic<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<()> {
    let content = serde_json::to_vec_pretty(value)?;
    write_bytes_atomic(path.as_ref(), &content)
}

/// Reads and deserializes a JSON file from `path`.
///
/// # Errors
///
/// Returns [`crate::error::RobsError::Io`] if the file cannot be read, or
/// [`crate::error::RobsError::Json`] if deserialization fails.
pub fn load_json<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T> {
    let content = fs::read(path.as_ref())?;
    let parsed = serde_json::from_slice(&content)?;
    Ok(parsed)
}

/// Serializes `value` as pretty-printed TOML and writes it atomically to `path`.
///
/// Converts through [`toml::Value`] so structs whose field declarations mix scalar and table
/// fields always emit valid TOML ordering (scalars before subtables). Uses the same `.tmp` +
/// `.bak` atomic replacement protocol as [`save_json_atomic`].
///
/// # Errors
///
/// Returns [`crate::error::RobsError::TomlSer`] if serialization fails, or
/// [`crate::error::RobsError::Io`] if filesystem operations fail.
pub fn save_toml_atomic<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<()> {
    let toml_val = toml::Value::try_from(value)?;
    let content = toml::to_string_pretty(&toml_val)?;
    write_bytes_atomic(path.as_ref(), content.as_bytes())
}

/// Reads and deserializes a TOML file from `path`.
///
/// # Errors
///
/// Returns [`crate::error::RobsError::Io`] if the file cannot be read, or
/// [`crate::error::RobsError::TomlDe`] if deserialization fails.
pub fn load_toml<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T> {
    let content = fs::read_to_string(path.as_ref())?;
    let parsed = toml::from_str(&content)?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("robs_core_{prefix}_{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn json_atomic_save_load_and_backup() {
        let dir = unique_temp_dir("json_atomic");
        let path = dir.join("collection.json");
        let bak_path = append_suffix(&path, ".bak");
        let tmp_path = append_suffix(&path, ".tmp");

        let mut col1 = SceneCollection::default();
        col1.name = "First Version".to_owned();
        col1.transition_duration_ms = 450;

        save_json_atomic(&path, &col1).expect("initial save");
        assert!(path.exists());
        assert!(!bak_path.exists());
        assert!(!tmp_path.exists());

        let loaded1: SceneCollection = load_json(&path).expect("load v1");
        assert_eq!(loaded1, col1);

        let mut col2 = col1.clone();
        col2.name = "Second Version".to_owned();
        save_json_atomic(&path, &col2).expect("overwrite save");
        assert!(path.exists());
        assert!(bak_path.exists());
        assert!(!tmp_path.exists());

        let loaded2: SceneCollection = load_json(&path).expect("load v2");
        let backup: SceneCollection = load_json(&bak_path).expect("load backup");
        assert_eq!(loaded2, col2);
        assert_eq!(backup, col1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_atomic_roundtrip_global_and_profile_config() {
        let dir = unique_temp_dir("toml_atomic");

        let global_path = dir.join("global.toml");
        let mut global = GlobalConfig::default();
        global.active_profile = "Streaming".to_owned();
        global.ui.studio_mode = true;
        global.ui.show_safe_areas = true;
        global.confirm_stream_start = true;

        save_toml_atomic(&global_path, &global).expect("save global toml");
        let loaded_global: GlobalConfig = load_toml(&global_path).expect("load global toml");
        assert_eq!(loaded_global, global);

        let profile_path = dir.join("profile.toml");
        let mut profile = ProfileConfig::default();
        profile.name = "Streaming".to_owned();
        profile.output_mode = OutputMode::Advanced;
        profile.video.base_width = 2560;
        profile.video.base_height = 1440;
        profile.simple_output.video_bitrate_kbps = 8_000;
        profile.advanced_output.split_time_secs = Some(3600);
        profile.websocket.enabled = true;
        profile.websocket.port = 4456;

        save_toml_atomic(&profile_path, &profile).expect("save profile toml");
        let loaded_profile: ProfileConfig = load_toml(&profile_path).expect("load profile toml");
        assert_eq!(loaded_profile, profile);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dock_layout_defaults_and_toml_json_roundtrip() {
        let dir = unique_temp_dir("dock_layout");

        let ui_default = UiConfig::default();
        assert!(!ui_default.mixer_vertical);
        assert_eq!(ui_default.dock_layout.left_width, 280.0);
        assert_eq!(ui_default.dock_layout.right_width, 280.0);
        assert_eq!(ui_default.dock_layout.top_height, 200.0);
        assert_eq!(ui_default.dock_layout.bottom_height, 260.0);
        assert!(ui_default.dock_layout.placements.is_empty());
        assert_eq!(DockAreaPosition::default(), DockAreaPosition::Bottom);

        let mut global = GlobalConfig::default();
        global.ui.mixer_vertical = true;
        global.ui.dock_layout = DockLayoutConfig {
            left_width: 344.0,
            right_width: 300.0,
            top_height: 180.0,
            bottom_height: 283.0,
            placements: vec![
                DockPlacement {
                    kind: "sources".to_owned(),
                    area: DockAreaPosition::Left,
                    visible: true,
                    order: 0,
                    size_px: 661.0,
                },
                DockPlacement {
                    kind: "scenes".to_owned(),
                    area: DockAreaPosition::Bottom,
                    visible: true,
                    order: 0,
                    size_px: 229.0,
                },
                DockPlacement {
                    kind: "mixer".to_owned(),
                    area: DockAreaPosition::Bottom,
                    visible: true,
                    order: 1,
                    size_px: 321.0,
                },
                DockPlacement {
                    kind: "stats".to_owned(),
                    area: DockAreaPosition::Floating,
                    visible: false,
                    order: 0,
                    size_px: 819.0,
                },
            ],
        };

        let toml_path = dir.join("global_docks.toml");
        save_toml_atomic(&toml_path, &global).expect("save global with dock layout");
        let loaded_toml: GlobalConfig =
            load_toml(&toml_path).expect("load global with dock layout");
        assert_eq!(loaded_toml, global);

        let json_path = dir.join("global_docks.json");
        save_json_atomic(&json_path, &global).expect("save global json");
        let loaded_json: GlobalConfig = load_json(&json_path).expect("load global json");
        assert_eq!(loaded_json, global);

        // Backward compatibility: older global.toml files lacking `[ui.dock_layout]` deserialize cleanly.
        let legacy_toml = r#"
active_profile = "Default"
active_collection = "Scenes"

[ui]
studio_mode = true
"#;
        let parsed_legacy: GlobalConfig =
            toml::from_str(legacy_toml).expect("parse legacy global.toml");
        assert!(parsed_legacy.ui.studio_mode);
        assert!(!parsed_legacy.ui.mixer_vertical);
        assert_eq!(parsed_legacy.ui.dock_layout, DockLayoutConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn obs32_settings_full_roundtrip_and_backward_compatibility() {
        let dir = unique_temp_dir("obs32_settings");

        // 1. Legacy minimal global.toml must populate all OBS 32 defaults accurately.
        let legacy_global: GlobalConfig = toml::from_str(
            r#"
active_profile = "OldProfile"
confirm_on_exit = false
"#,
        )
        .expect("parse legacy global");
        assert_eq!(legacy_global.active_profile, "OldProfile");
        assert!(!legacy_global.confirm_on_exit);
        assert_eq!(legacy_global.language, "en-US");
        assert_eq!(legacy_global.update_branch, "stable");
        assert!(legacy_global.enable_auto_updates);
        assert!(legacy_global.sys_tray_enabled);
        assert!(legacy_global.automatic_collection_search);
        assert!(legacy_global.studio_mode_labels);
        assert!(legacy_global.studio_swap_scenes);
        assert!(legacy_global.multiview_mouse_switch);
        assert!(legacy_global.multiview_draw_names);
        assert!(legacy_global.multiview_draw_areas);
        assert_eq!(legacy_global.multiview_layout, 0);
        assert_eq!(legacy_global.process_priority, ProcessPriority::Normal);
        assert!(legacy_global.browser_hw_accel);
        assert_eq!(legacy_global.hotkey_focus_type, HotkeyFocusType::NeverDisable);
        assert_eq!(legacy_global.ui.theme, "Yami");
        assert_eq!(legacy_global.ui.theme_variant, "Default");
        assert_eq!(legacy_global.ui.density, UiDensity::Normal);
        assert!(legacy_global.ui.show_dock_toolbars);
        assert!(!legacy_global.ui.side_docks);
        assert!(legacy_global.ui.preview_enabled);
        assert!(legacy_global.ui.custom_browser_docks.is_empty());
        assert_eq!(legacy_global.accessibility, AccessibilityConfig::default());

        // 2. Legacy minimal profile.toml must populate all OBS 32 defaults accurately.
        let legacy_profile: ProfileConfig = toml::from_str(
            r#"
name = "OldStream"
output_mode = "Advanced"

[stream]
service = "Twitch"

[simple_output]
video_bitrate_kbps = 7500

[advanced_output]
stream_track = 3

[network]
auto_reconnect = false
"#,
        )
        .expect("parse legacy profile");
        assert_eq!(legacy_profile.name, "OldStream");
        assert_eq!(legacy_profile.stream.twitch_addon, "None");
        assert!(legacy_profile.stream.multitrack_max_bitrate_auto);
        assert_eq!(legacy_profile.stream.multitrack_max_bitrate_kbps, 10_000);
        assert!(legacy_profile.stream.multitrack_max_tracks_auto);
        assert_eq!(legacy_profile.stream.multitrack_max_tracks, 5);
        assert_eq!(legacy_profile.stream.whip_simulcast_layers, 1);
        assert_eq!(legacy_profile.simple_output.rec_encoder, "Same as stream");
        assert_eq!(legacy_profile.simple_output.rec_audio_encoder, "aac");
        assert_eq!(legacy_profile.simple_output.rec_tracks_mask, 1);
        assert_eq!(legacy_profile.simple_output.replay_buffer_prefix, "Replay");
        assert_eq!(legacy_profile.advanced_output.video_encoder, "obs_x264");
        assert_eq!(legacy_profile.advanced_output.audio_encoder, "ffmpeg_aac");
        assert_eq!(legacy_profile.advanced_output.vod_track, 2);
        assert_eq!(legacy_profile.advanced_output.rescale_width, 1920);
        assert_eq!(legacy_profile.advanced_output.rescale_height, 1080);
        assert_eq!(legacy_profile.advanced_output.rate_control, "CBR");
        assert_eq!(legacy_profile.advanced_output.bitrate_kbps, 6_000);
        assert_eq!(legacy_profile.advanced_output.bufsize_kbps, 6_000);
        assert_eq!(legacy_profile.advanced_output.keyint_sec, 2);
        assert_eq!(legacy_profile.advanced_output.preset, "veryfast");
        assert_eq!(legacy_profile.advanced_output.profile, "high");
        assert_eq!(legacy_profile.advanced_output.tune, "(None)");
        assert_eq!(legacy_profile.advanced_output.rec_type, AdvancedRecType::Standard);
        assert_eq!(legacy_profile.advanced_output.rec_video_encoder, "Use stream encoder");
        assert_eq!(legacy_profile.advanced_output.rec_rate_control, "CQP");
        assert_eq!(legacy_profile.advanced_output.rec_bitrate_kbps, 16_000);
        assert_eq!(legacy_profile.advanced_output.rec_cq_level, 20);
        assert_eq!(legacy_profile.advanced_output.rec_preset, "p5");
        assert_eq!(legacy_profile.advanced_output.rec_tune, "hq");
        assert_eq!(
            legacy_profile.advanced_output.filename_formatting,
            "%CCYY-%MM-%DD %hh-%mm-%ss"
        );
        assert_eq!(legacy_profile.advanced_output.ffmpeg_format, "mp4");
        assert_eq!(legacy_profile.advanced_output.ffmpeg_video_bitrate_kbps, 2_500);
        assert_eq!(legacy_profile.advanced_output.ffmpeg_audio_bitrate_kbps, 160);
        assert_eq!(legacy_profile.advanced_output.replay_buffer_secs, 20);
        assert_eq!(legacy_profile.advanced_output.replay_buffer_max_mb, 512);
        assert_eq!(legacy_profile.advanced_output.replay_buffer_prefix, "Replay");
        assert_eq!(legacy_profile.audio_devices, AudioDeviceConfig::default());
        assert!(legacy_profile.network.stream_delay_preserve);
        assert_eq!(legacy_profile.network.bind_ip, "default");
        assert_eq!(legacy_profile.network.ip_family, IpFamily::Both);
        assert!(!legacy_profile.network.new_socket_loop_enabled);

        // 3. Full non-default roundtrip via TOML and JSON for both GlobalConfig and ProfileConfig.
        let mut global = GlobalConfig::default();
        global.language = "de-DE".to_owned();
        global.open_stats_on_startup = true;
        global.hide_obs_from_capture = true;
        global.update_branch = "beta".to_owned();
        global.record_when_streaming = true;
        global.keep_recording_when_stream_stops = true;
        global.replay_buffer_while_streaming = true;
        global.keep_replay_buffer_stream_stops = true;
        global.hide_projector_cursor = true;
        global.projector_always_on_top = true;
        global.save_projectors = true;
        global.close_existing_projectors = true;
        global.sys_tray_when_started = true;
        global.sys_tray_minimize_to_tray = true;
        global.overflow_hidden = true;
        global.overflow_always_visible = true;
        global.overflow_selection_hidden = true;
        global.transition_on_double_click = true;
        global.studio_mode_labels = false;
        global.studio_swap_scenes = false;
        global.multiview_layout = 4;
        global.process_priority = ProcessPriority::AboveNormal;
        global.browser_hw_accel = false;
        global.hotkey_focus_type = HotkeyFocusType::DisableOutOfFocus;
        global.always_on_top = true;
        global.accessibility = AccessibilityConfig::color_blind_preset();
        global.ui.theme = "Yami".to_owned();
        global.ui.theme_variant = "Grey".to_owned();
        global.ui.density = UiDensity::Compact;
        global.ui.show_dock_toolbars = false;
        global.ui.side_docks = true;
        global.ui.preview_enabled = false;
        global.ui.custom_browser_docks = vec![
            ("Chat".to_owned(), "https://example.com/chat".to_owned()),
            ("Alerts".to_owned(), "https://example.com/alerts".to_owned()),
        ];

        let global_toml = dir.join("global_obs32.toml");
        save_toml_atomic(&global_toml, &global).expect("save obs32 global toml");
        let loaded_global: GlobalConfig =
            load_toml(&global_toml).expect("load obs32 global toml");
        assert_eq!(loaded_global, global);

        let mut profile = ProfileConfig::default();
        profile.stream.custom_server = "rtmps://ingest.example.com/live".to_owned();
        profile.stream.use_auth = true;
        profile.stream.auth_username = "streamer".to_owned();
        profile.stream.auth_password = "secret".to_owned();
        profile.stream.bandwidth_test = true;
        profile.stream.twitch_addon = "BTTV + FFZ".to_owned();
        profile.stream.multitrack_video_enabled = true;
        profile.stream.multitrack_max_bitrate_auto = false;
        profile.stream.multitrack_max_bitrate_kbps = 12_000;
        profile.stream.multitrack_max_tracks_auto = false;
        profile.stream.multitrack_max_tracks = 3;
        profile.stream.whip_simulcast_layers = 3;
        profile.simple_output.use_advanced_encoder = true;
        profile.simple_output.custom_encoder_settings = "bframes=2".to_owned();
        profile.simple_output.vod_track_enabled = true;
        profile.simple_output.filename_without_space = true;
        profile.simple_output.rec_tracks_mask = 0b11;
        profile.simple_output.replay_buffer_suffix = "_clip".to_owned();
        profile.advanced_output.rescale_enabled = true;
        profile.advanced_output.rescale_filter = ScaleType::Lanczos;
        profile.advanced_output.rec_type = AdvancedRecType::CustomFfmpeg;
        profile.advanced_output.split_enabled = true;
        profile.advanced_output.split_mode = SplitFileMode::Size;
        profile.advanced_output.overwrite_if_exists = true;
        profile.advanced_output.auto_remux_mp4 = true;
        profile.advanced_output.replay_buffer_enabled = true;
        profile.audio_devices.desktop_audio_2 = "wasapi_loopback_2".to_owned();
        profile.audio_devices.meter_decay_rate = MeterDecayRate::Medium;
        profile.audio_devices.peak_meter_type = PeakMeterType::TruePeak;
        profile.audio_devices.low_latency_buffering = true;
        profile.network.bind_ip = "192.168.1.50".to_owned();
        profile.network.ip_family = IpFamily::Ipv4Only;
        profile.network.new_socket_loop_enabled = true;

        let profile_toml = dir.join("profile_obs32.toml");
        save_toml_atomic(&profile_toml, &profile).expect("save obs32 profile toml");
        let loaded_profile: ProfileConfig =
            load_toml(&profile_toml).expect("load obs32 profile toml");
        assert_eq!(loaded_profile, profile);

        let _ = fs::remove_dir_all(&dir);
    }
}
