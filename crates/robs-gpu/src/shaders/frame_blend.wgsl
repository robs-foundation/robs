// Hardware-accelerated linear-light temporal frame blending shaders for ROBS.
//
// Input sub-frames are bound through sRGB views (`Rgba8UnormSrgb` / `Bgra8UnormSrgb`) so the
// GPU converts sRGB -> physical linear light on sample, accumulates weighted linear light in
// `Rgba16Float` targets (single-pass Even box shutter or dual-target Soft tent shutter), and
// resolves back to `Rgba8UnormSrgb` (hardware linear -> sRGB).

struct BlendUniforms {
    // weights.x = weight for current output frame accumulator
    // weights.y = weight for next output frame accumulator (Soft mode)
    // weights.z / .w = reserved
    weights: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: BlendUniforms;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> VsOut {
    var out: VsOut;
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

// Even (box shutter): accumulates weighted linear light into one Rgba16Float target using
// additive GPU blending (One + One).
@fragment
fn fs_accumulate_single(in: VsOut) -> @location(0) vec4<f32> {
    let rgb = textureSample(src_tex, src_sampler, in.uv).rgb;
    let w = u.weights.x;
    return vec4<f32>(rgb * w, w);
}

struct DualOut {
    @location(0) curr: vec4<f32>,
    @location(1) next: vec4<f32>,
}

// Soft (triangular / tent shutter): samples the input sRGB frame once and mixes linear light
// into both the current and next output frame accumulators simultaneously.
@fragment
fn fs_accumulate_dual(in: VsOut) -> DualOut {
    let rgb = textureSample(src_tex, src_sampler, in.uv).rgb;
    let w0 = u.weights.x;
    let w1 = u.weights.y;
    var out: DualOut;
    out.curr = vec4<f32>(rgb * w0, w0);
    out.next = vec4<f32>(rgb * w1, w1);
    return out;
}

// Resolves accumulated linear light (RGB / total_weight) into the sRGB destination texture.
@fragment
fn fs_resolve(in: VsOut) -> @location(0) vec4<f32> {
    let acc = textureSample(src_tex, src_sampler, in.uv);
    let rgb = clamp(acc.rgb / max(acc.a, 1e-5), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, 1.0);
}
