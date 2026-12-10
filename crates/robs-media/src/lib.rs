//! Clean-room media pipeline crate for ROBS.
//!
//! Provides packet representation, DTS-ordered packet interleaving, Hybrid
//! Fragmented MP4/MOV and FLV container muxers, an in-memory Replay Buffer,
//! streaming service profiles, software/CLI encoders, an AMF0 codec, a
//! pure-Rust RTMP 1.0 streaming client with OBS-grade congestion control, and
//! RAII output session management.

#![warn(missing_docs)]

pub mod amf0;
pub mod clip_compressor;
pub mod encoder;
pub mod error;
pub mod ffmpeg_h264;
pub mod flv_mux;
pub mod interleaver;
pub mod mf_recorder;
pub mod mf_replay_buffer;
pub mod mp4_mux;
pub mod output;
pub mod packet;
pub mod replay_buffer;
pub mod rtmp;
pub mod service;

pub use crate::amf0::Amf0Value;
pub use crate::clip_compressor::{
    BYTES_PER_TARGET_MB, ClipCompressionConfig, ClipCompressionPlan, ClipCompressionResult,
    ClipCompressorJob, ClipFpsCap, ClipProbeInfo, ClipResolutionCap, DEFAULT_SIZE_SAFETY_FACTOR,
    compress_clip_blocking, compute_clip_compression_plan, default_compressed_clip_path,
    probe_clip,
};
pub use crate::encoder::{
    AudioEncoder, AudioEncoderConfig, FfmpegCliRecorder, MjpegVideoEncoder, PcmS16AudioEncoder,
    RateControl, SyntheticH264Encoder, VideoEncoder, VideoEncoderConfig,
};
pub use crate::error::{MediaError, MediaResult};
pub use crate::ffmpeg_h264::{FfmpegH264Encoder, build_avcc_record};
pub use crate::flv_mux::{FlvMuxer, encode_audio_tag_payload, encode_video_tag_payload};
pub use crate::interleaver::PacketInterleaver;
pub use crate::mf_recorder::{
    MfMp4Recorder, MfRecorderConfig, MfRecorderStats, format_obs_filename, rgba_to_nv12,
};
pub use crate::mf_replay_buffer::{MfReplayBuffer, MfReplayConfig, MfReplaySaveJob};
pub use crate::mp4_mux::{
    HybridMp4Config, HybridMp4Muxer, Mp4AudioTrackConfig, Mp4FinalStats, Mp4Flavor,
    Mp4VideoTrackConfig,
};
pub use crate::output::{MonotonicTimer, OutputManager, OutputStats, RecordingSession, RecordingSummary};
pub use crate::packet::{AudioCodec, EncoderPacket, NalPriority, PacketKind, VideoCodec};
pub use crate::replay_buffer::{ReplayBuffer, ReplayBufferConfig};
pub use crate::rtmp::{
    DynamicBitrateController, FrameDropController, ReconnectBackoff, RtmpClient, RtmpConfig,
    RtmpStats, parse_rtmp_url,
};
pub use crate::service::{ServiceRegistry, StreamProtocol, StreamingService};
