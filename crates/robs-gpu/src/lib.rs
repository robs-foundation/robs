//! Clean-room `wgpu` + WGSL GPU compositor, scalers, video filters, 3D LUTs,
//! color-space conversion matrices, and built-in OBS scene transitions for ROBS.

#![warn(missing_docs)]

pub mod blend;
pub mod color_matrix;
pub mod compositor;
pub mod context;
pub mod error;
pub mod filters;
pub mod frame_blender;
pub mod lut;
pub mod target;
pub mod transitions;

pub use crate::blend::{REPLACE_BLEND, STRAIGHT_ALPHA_BLEND, blend_state_for_mode};
pub use crate::color_matrix::{YuvMatrices, rgb_to_yuv_cpu, yuv_matrices, yuv_to_rgb_cpu};
pub use crate::compositor::{SceneCompositor, SourceTexture};
pub use crate::context::GpuContext;
pub use crate::error::{GpuError, GpuResult};
pub use crate::filters::{
    HdrTonemapMode, MAX_RENDER_DELAY_MS, MaskBlendMode, RenderDelayRing, VideoFilterParams,
    VideoFilterPipeline, compute_color_correction_matrix, obs_contrast_factor, obs_gamma_exponent,
    rgb_to_rec709_cbcr,
};
pub use crate::frame_blender::{
    FrameBlendShape, MAX_FRAME_BLEND_FPS, MAX_SUBFRAMES_PER_TICK, frame_blend_fps_options,
    is_frame_blending_filter, parse_frame_blend_filter, snap_blend_fps,
};
pub use crate::lut::{
    Lut3D, identity_lut, load_cube_file, parse_cube_str, unpack_hald_png_512,
};
pub use crate::target::{
    AsyncReadbackRing, DEFAULT_TARGET_FORMAT, ReadbackRing, RenderTarget, align_bytes_per_row,
    readback_texture_rgba8,
};
pub use crate::transitions::{
    BuiltinLumaMask, TransitionParams, TransitionPipeline, WipeDirection, generate_luma_mask_rgba8,
};
