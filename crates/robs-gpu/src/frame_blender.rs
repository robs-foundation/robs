//! Hardware-accelerated linear-light temporal Frame Blending for smooth high-FPS motion blur.
//!
//! Captures multiple sub-frames per output frame (e.g., 240 FPS blended down to 60 FPS) and
//! averages them in physical linear light (`Rgba16Float` accumulators sampled via sRGB views),
//! supporting both **Even** (box shutter) and **Soft** (dual-accumulator triangular tent shutter)
//! weighting curves. Compatible with both ROBS's built-in `"frame_blending_filter"` and imported
//! `"hasteclip_frame_blending"` filter records.

use bytemuck::{Pod, Zeroable};
use robs_core::settings::Settings;
use serde::{Deserialize, Serialize};

use crate::blend::REPLACE_BLEND;
use crate::context::GpuContext;
use crate::error::{GpuError, GpuResult};

const FRAME_BLEND_WGSL: &str = include_str!("shaders/frame_blend.wgsl");

/// Maximum supported frame-blending capture rate in frames per second.
pub const MAX_FRAME_BLEND_FPS: u32 = 480;

/// Maximum sub-frames blended in a single output tick.
pub const MAX_SUBFRAMES_PER_TICK: usize = 12;

/// Temporal shutter weighting curve used by Frame Blending.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FrameBlendShape {
    /// Equal box-shutter weights across all sub-frames in the output frame window.
    #[default]
    Even = 0,
    /// Overlapping triangular tent weights peaking at mid-frame and fading smoothly across
    /// adjacent output frames.
    Soft = 1,
}

impl FrameBlendShape {
    /// Converts a persisted integer (`0` = Even, `1` = Soft) into a [`FrameBlendShape`].
    #[must_use]
    pub const fn from_i64(val: i64) -> Self {
        match val {
            1 => Self::Soft,
            _ => Self::Even,
        }
    }

    /// Returns the integer setting value (`0` = Even, `1` = Soft).
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::Even => 0,
            Self::Soft => 1,
        }
    }
}

/// Returns `true` if `type_id` identifies the built-in Frame Blending filter (or its
/// OBS plugin alias `"hasteclip_frame_blending"`).
#[must_use]
pub fn is_frame_blending_filter(type_id: &str) -> bool {
    matches!(
        type_id,
        "frame_blending_filter" | "hasteclip_frame_blending"
    )
}

/// Computes all valid whole-multiple blend FPS options (`2x..=8x`, capped at [`MAX_FRAME_BLEND_FPS`])
/// for a given `canvas_fps`.
///
/// Returns `(fps, multiplier)` pairs.
#[must_use]
pub fn frame_blend_fps_options(canvas_fps: f64) -> Vec<(u32, u32)> {
    let base = canvas_fps.round().clamp(1.0, 240.0) as u32;
    let mut out = Vec::new();
    for mult in 2..=8u32 {
        let fps = base.saturating_mul(mult);
        if fps <= MAX_FRAME_BLEND_FPS {
            out.push((fps, mult));
        }
    }
    out
}

/// Snaps a requested `blend_fps` to the nearest valid whole multiple of `canvas_fps` (`>= 2x`,
/// `<= MAX_FRAME_BLEND_FPS`). Returns `None` if `canvas_fps` is too high to blend (`> 240`).
#[must_use]
pub fn snap_blend_fps(requested_fps: i64, canvas_fps: f64) -> Option<(u32, u32)> {
    let options = frame_blend_fps_options(canvas_fps);
    if options.is_empty() {
        return None;
    }
    if requested_fps <= 0 {
        // Default to 4x when available, else highest available multiple.
        return options
            .iter()
            .copied()
            .find(|&(_, m)| m == 4)
            .or_else(|| options.last().copied());
    }
    let req = requested_fps as u32;
    options
        .into_iter()
        .min_by_key(|&(fps, _)| fps.abs_diff(req))
}

/// Extracts `(snapped_blend_fps, shape)` from a filter record if it is a Frame Blending filter
/// and `canvas_fps` allows at least `2x` blending.
#[must_use]
pub fn parse_frame_blend_filter(
    type_id: &str,
    settings: &Settings,
    canvas_fps: f64,
) -> Option<(u32, FrameBlendShape)> {
    if !is_frame_blending_filter(type_id) {
        return None;
    }
    let raw_fps = if settings.contains_key("blend_fps") {
        settings.get_i64("blend_fps")
    } else {
        240
    };
    let (snapped_fps, _mult) = snap_blend_fps(raw_fps, canvas_fps)?;
    let shape = FrameBlendShape::from_i64(settings.get_i64("blend_shape"));
    Some((snapped_fps, shape))
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct BlendUniforms {
    weights: [f32; 4],
}

/// Precompiled `wgpu` pipelines for single-target Even accumulation, dual-target Soft
/// accumulation, and linear-to-sRGB resolve.
pub(crate) struct FrameBlendPipeline {
    bgl: wgpu::BindGroupLayout,
    accum_single_pipeline: wgpu::RenderPipeline,
    accum_dual_pipeline: wgpu::RenderPipeline,
    resolve_pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    uniform_stride: u32,
    sampler: wgpu::Sampler,
}

impl FrameBlendPipeline {
    /// Compiles all Frame Blending render pipelines once for `output_format`.
    pub(crate) fn new(ctx: &GpuContext, output_format: wgpu::TextureFormat) -> Self {
        let device = ctx.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("robs-gpu-frame-blend-shader"),
            source: wgpu::ShaderSource::Wgsl(FRAME_BLEND_WGSL.into()),
        });

        // Use a dynamic-offset uniform buffer so all N sub-frame weights upload in one batch.
        let bgl_dyn = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("robs-gpu-frame-blend-dyn-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<BlendUniforms>() as u64,
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("robs-gpu-frame-blend-layout"),
            bind_group_layouts: &[Some(&bgl_dyn)],
            immediate_size: 0,
        });

        let additive_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };

        let accum_target = wgpu::ColorTargetState {
            format: wgpu::TextureFormat::Rgba16Float,
            blend: Some(additive_blend),
            write_mask: wgpu::ColorWrites::ALL,
        };

        let make_pipeline =
            |label: &str, entry: &str, targets: &[Option<wgpu::ColorTargetState>]| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_fullscreen"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[],
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some(entry),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets,
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            };

        let accum_single_pipeline = make_pipeline(
            "robs-gpu-frame-blend-accum-single",
            "fs_accumulate_single",
            &[Some(accum_target.clone())],
        );
        let accum_dual_pipeline = make_pipeline(
            "robs-gpu-frame-blend-accum-dual",
            "fs_accumulate_dual",
            &[Some(accum_target.clone()), Some(accum_target)],
        );
        let resolve_pipeline = make_pipeline(
            "robs-gpu-frame-blend-resolve",
            "fs_resolve",
            &[Some(wgpu::ColorTargetState {
                format: output_format,
                blend: Some(REPLACE_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        );

        let align = device
            .limits()
            .min_uniform_buffer_offset_alignment
            .max(256);
        let uniform_stride =
            (std::mem::size_of::<BlendUniforms>() as u32).div_ceil(align) * align;
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("robs-gpu-frame-blend-uniforms"),
            size: u64::from(uniform_stride) * ((MAX_SUBFRAMES_PER_TICK + 2) as u64),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sampler = ctx.create_nearest_sampler(wgpu::AddressMode::ClampToEdge);

        Self {
            bgl: bgl_dyn,
            accum_single_pipeline,
            accum_dual_pipeline,
            resolve_pipeline,
            uniform_buf,
            uniform_stride,
            sampler,
        }
    }

    fn make_bg(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("robs-gpu-frame-blend-bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniform_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(std::mem::size_of::<BlendUniforms>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }
}

/// Reusable staging texture slot holding one uploaded sub-frame before accumulation.
struct SubframeSlot {
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    bg: wgpu::BindGroup,
}

/// Per-source `Rgba16Float` dual-accumulator state for linear-light Frame Blending.
pub(crate) struct SourceFrameBlendState {
    width: u32,
    height: u32,
    shape: FrameBlendShape,
    staging: Vec<SubframeSlot>,
    accum_curr_tex: wgpu::Texture,
    accum_curr_view: wgpu::TextureView,
    accum_curr_bg: wgpu::BindGroup,
    accum_next_tex: wgpu::Texture,
    accum_next_view: wgpu::TextureView,
    accum_next_bg: wgpu::BindGroup,
    curr_has_weight: bool,
}

impl SourceFrameBlendState {
    fn new(
        device: &wgpu::Device,
        pipeline: &FrameBlendPipeline,
        width: u32,
        height: u32,
        shape: FrameBlendShape,
    ) -> Self {
        let make_accum = |label: &str| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = pipeline.make_bg(device, &view);
            (tex, view, bg)
        };

        let (accum_curr_tex, accum_curr_view, accum_curr_bg) =
            make_accum("robs-gpu-frame-blend-accum-curr");
        let (accum_next_tex, accum_next_view, accum_next_bg) =
            make_accum("robs-gpu-frame-blend-accum-next");

        Self {
            width,
            height,
            shape,
            staging: Vec::with_capacity(4),
            accum_curr_tex,
            accum_curr_view,
            accum_curr_bg,
            accum_next_tex,
            accum_next_view,
            accum_next_bg,
            curr_has_weight: false,
        }
    }

    /// Uploads `frames` (each `(is_bgra, pixel_bytes)` at `self.width x self.height`) and blends
    /// them in linear light into `dst_view` in a single GPU command submission.
    pub(crate) fn blend_into(
        &mut self,
        ctx: &GpuContext,
        pipeline: &FrameBlendPipeline,
        frames: &[(bool, &[u8])],
        shape: FrameBlendShape,
        dst_view: &wgpu::TextureView,
    ) -> GpuResult<()> {
        if frames.is_empty() {
            return Ok(());
        }
        let count = frames.len().min(MAX_SUBFRAMES_PER_TICK);
        let frames = &frames[frames.len() - count..];

        if self.shape != shape {
            self.shape = shape;
            self.curr_has_weight = false;
        }

        let device = ctx.device();
        let queue = ctx.queue();
        let bytes_per_row = self
            .width
            .checked_mul(4)
            .ok_or(GpuError::InvalidDimensions(self.width, self.height))?;
        let expected_len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or(GpuError::InvalidDimensions(self.width, self.height))?;

        // Ensure staging slots exist and match each sub-frame's sRGB pixel format, then upload all.
        let mut uniform_bytes =
            vec![0u8; (pipeline.uniform_stride as usize) * (count + 1)];

        for (i, &(is_bgra, pixels)) in frames.iter().enumerate() {
            if pixels.len() != expected_len {
                return Err(GpuError::Other(format!(
                    "frame blend sub-frame {i} byte length mismatch: expected {expected_len}, got {}",
                    pixels.len()
                )));
            }
            let fmt = if is_bgra {
                wgpu::TextureFormat::Bgra8UnormSrgb
            } else {
                wgpu::TextureFormat::Rgba8UnormSrgb
            };
            let need_alloc = self
                .staging
                .get(i)
                .is_none_or(|slot| slot.format != fmt);
            if need_alloc {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("robs-gpu-frame-blend-subframe"),
                    size: wgpu::Extent3d {
                        width: self.width,
                        height: self.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: fmt,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bg = pipeline.make_bg(device, &view);
                let slot = SubframeSlot {
                    format: fmt,
                    texture,
                    _view: view,
                    bg,
                };
                if i < self.staging.len() {
                    self.staging[i] = slot;
                } else {
                    self.staging.push(slot);
                }
            }

            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.staging[i].texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(self.height),
                },
                wgpu::Extent3d {
                    width: self.width,
                    height: self.height,
                    depth_or_array_layers: 1,
                },
            );

            let (w_curr, w_next) = match shape {
                FrameBlendShape::Even => (1.0 / (count as f32), 0.0),
                FrameBlendShape::Soft => {
                    let t = (i as f32 + 0.5) / (count as f32);
                    (1.0 - t, t)
                }
            };
            let uni = BlendUniforms {
                weights: [w_curr, w_next, 0.0, 0.0],
            };
            let off = i * (pipeline.uniform_stride as usize);
            let raw = bytemuck::bytes_of(&uni);
            uniform_bytes[off..off + raw.len()].copy_from_slice(raw);
        }

        queue.write_buffer(&pipeline.uniform_buf, 0, &uniform_bytes);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("robs-gpu-frame-blend-encoder"),
        });

        match shape {
            FrameBlendShape::Even => {
                for i in 0..count {
                    let load = if i == 0 {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    };
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("robs-gpu-frame-blend-even-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &self.accum_curr_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(&pipeline.accum_single_pipeline);
                    pass.set_bind_group(
                        0,
                        &self.staging[i].bg,
                        &[(i as u32) * pipeline.uniform_stride],
                    );
                    pass.draw(0..3, 0..1);
                }
                self.curr_has_weight = false;
            }
            FrameBlendShape::Soft => {
                for i in 0..count {
                    let curr_load = if i == 0 && !self.curr_has_weight {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    };
                    let next_load = if i == 0 {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    };
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("robs-gpu-frame-blend-soft-pass"),
                        color_attachments: &[
                            Some(wgpu::RenderPassColorAttachment {
                                view: &self.accum_curr_view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: curr_load,
                                    store: wgpu::StoreOp::Store,
                                },
                            }),
                            Some(wgpu::RenderPassColorAttachment {
                                view: &self.accum_next_view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: next_load,
                                    store: wgpu::StoreOp::Store,
                                },
                            }),
                        ],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(&pipeline.accum_dual_pipeline);
                    pass.set_bind_group(
                        0,
                        &self.staging[i].bg,
                        &[(i as u32) * pipeline.uniform_stride],
                    );
                    pass.draw(0..3, 0..1);
                }
            }
        }

        // Resolve linear-light `accum_curr` into the sRGB destination source texture.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("robs-gpu-frame-blend-resolve-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline.resolve_pipeline);
            pass.set_bind_group(
                0,
                &self.accum_curr_bg,
                &[(count as u32) * pipeline.uniform_stride],
            );
            pass.draw(0..3, 0..1);
        }

        queue.submit(std::iter::once(encoder.finish()));

        // In Soft mode, promote `accum_next` (which holds the trailing ramp) to `accum_curr`
        // for the next output frame so consecutive frames hand over seamlessly.
        if shape == FrameBlendShape::Soft {
            std::mem::swap(&mut self.accum_curr_tex, &mut self.accum_next_tex);
            std::mem::swap(&mut self.accum_curr_view, &mut self.accum_next_view);
            std::mem::swap(&mut self.accum_curr_bg, &mut self.accum_next_bg);
            self.curr_has_weight = true;
        }

        Ok(())
    }

    pub(crate) fn matches_dims(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }
}

/// Creates a new [`SourceFrameBlendState`] bound to `pipeline` for `width x height`.
pub(crate) fn create_source_blend_state(
    device: &wgpu::Device,
    pipeline: &FrameBlendPipeline,
    width: u32,
    height: u32,
    shape: FrameBlendShape,
) -> SourceFrameBlendState {
    SourceFrameBlendState::new(device, pipeline, width, height, shape)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::{DEFAULT_TARGET_FORMAT, RenderTarget, readback_texture_rgba8};

    #[test]
    fn frame_blend_options_and_snapping_produce_whole_multiples() {
        assert_eq!(
            frame_blend_fps_options(60.0),
            vec![
                (120, 2),
                (180, 3),
                (240, 4),
                (300, 5),
                (360, 6),
                (420, 7),
                (480, 8),
            ]
        );
        assert_eq!(snap_blend_fps(240, 60.0), Some((240, 4)));
        assert_eq!(snap_blend_fps(250, 60.0), Some((240, 4)));
        assert_eq!(snap_blend_fps(0, 60.0), Some((240, 4)));
        assert_eq!(snap_blend_fps(240, 240.0), Some((480, 2)));

        let mut s = Settings::new();
        s.set_i64("blend_fps", 240);
        s.set_i64("blend_shape", 1);
        assert_eq!(
            parse_frame_blend_filter("frame_blending_filter", &s, 60.0),
            Some((240, FrameBlendShape::Soft))
        );
        assert_eq!(
            parse_frame_blend_filter("hasteclip_frame_blending", &s, 60.0),
            Some((240, FrameBlendShape::Soft))
        );
    }

    #[test]
    fn gpu_even_and_soft_blending_operates_in_physical_linear_light() {
        let Ok(ctx) = GpuContext::new_headless() else {
            return;
        };
        let pipeline = FrameBlendPipeline::new(&ctx, DEFAULT_TARGET_FORMAT);
        let target = RenderTarget::new(ctx.device(), 4, 4, DEFAULT_TARGET_FORMAT, "fb-test")
            .expect("render target");
        let mut state = create_source_blend_state(ctx.device(), &pipeline, 4, 4, FrameBlendShape::Even);

        let black = vec![0u8; 4 * 4 * 4];
        let white = vec![255u8; 4 * 4 * 4];

        // Even blend of 50% black + 50% white in physical linear light:
        // linear 0.5 -> sRGB ≈ 187 (whereas naive gamma-space averaging would give 127).
        state
            .blend_into(
                &ctx,
                &pipeline,
                &[(false, black.as_slice()), (false, white.as_slice())],
                FrameBlendShape::Even,
                target.view(),
            )
            .expect("even blend");
        let rgba = readback_texture_rgba8(&ctx, &target).expect("readback");
        assert!(
            (182..=192).contains(&rgba[0]),
            "expected linear-light 50% midpoint ~187, got {}",
            rgba[0]
        );
        assert_eq!(rgba[3], 255);

        // Soft tent blend: frame 0 = pure white (populates next tail with white),
        // frame 1 = pure black -> output should retain smooth white handoff (~187) instead of pure 0.
        state
            .blend_into(
                &ctx,
                &pipeline,
                &[(false, white.as_slice()), (false, white.as_slice())],
                FrameBlendShape::Soft,
                target.view(),
            )
            .expect("soft frame 0");
        state
            .blend_into(
                &ctx,
                &pipeline,
                &[(false, black.as_slice()), (false, black.as_slice())],
                FrameBlendShape::Soft,
                target.view(),
            )
            .expect("soft frame 1");
        let rgba_soft = readback_texture_rgba8(&ctx, &target).expect("readback");
        assert!(
            (175..=198).contains(&rgba_soft[0]),
            "expected Soft tent handoff ~187 between white and black frames, got {}",
            rgba_soft[0]
        );
    }
}
