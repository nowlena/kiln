// The 2D layer (kiln-render, Phase 5; docs/DECISIONS.md D37).
//
// Every rect, line and glyph is one "segment" instance: a quad from `a` to
// `b`, `half_width` pixels either side. A rect is a horizontal segment
// through its middle; a glyph is a rect that samples the font atlas; a line
// is any segment. One instanced draw draws them all, in order.
//
// Coordinates are pixels, origin at the top-left, y down. Colours arrive as
// sRGB bytes (kiln's `Color`) and are decoded to linear here; the output is
// premultiplied alpha, blended with (One, OneMinusSrcAlpha).
//
// This file is reloaded while the program runs (D40): save it and the
// change shows up within a quarter of a second.

struct Globals {
    // 2 / target size: pixels to clip space.
    to_clip: vec2<f32>,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct Instance {
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    // Negative: an anti-aliased line (soft 1-pixel edges). Positive: a
    // hard-edged rect or glyph, exact on whole pixels.
    @location(2) half_width: f32,
    // Atlas rectangle: (u0, v0, u1, v1).
    @location(3) uv: vec4<f32>,
    // sRGB bytes in memory order B, G, R, A.
    @location(4) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // Premultiplied linear colour.
    @location(1) color: vec4<f32>,
    // For anti-aliased lines: distance along the line from `a`, and across
    // it from the centre line, in pixels.
    @location(2) along_across: vec2<f32>,
    // x: the line's length; y: its half-width; z: 1 if anti-aliased.
    @location(3) @interpolate(flat) shape: vec3<f32>,
};

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3(2.4));
    return select(high, low, c <= vec3(0.04045));
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, instance: Instance) -> VertexOut {
    // Corners of a triangle strip: (0,0) (1,0) (0,1) (1,1).
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    let soft = instance.half_width < 0.0;
    let half = abs(instance.half_width);
    // Anti-aliased lines get a 1-pixel apron for their soft edge.
    let pad = select(0.0, 1.0, soft);

    let d = instance.b - instance.a;
    let len = length(d);
    let dir = select(vec2(1.0, 0.0), d / len, len > 0.0);
    let normal = vec2(-dir.y, dir.x);
    let along = mix(-pad, len + pad, corner.x);
    let across = mix(-(half + pad), half + pad, corner.y);
    let p = instance.a + dir * along + normal * across;

    var out: VertexOut;
    out.position = vec4(p.x * globals.to_clip.x - 1.0, 1.0 - p.y * globals.to_clip.y, 0.0, 1.0);
    out.uv = mix(instance.uv.xy, instance.uv.zw, corner);
    let rgb = srgb_to_linear(instance.color.zyx);
    let alpha = instance.color.w;
    out.color = vec4(rgb * alpha, alpha);
    out.along_across = vec2(along, across);
    out.shape = vec3(len, half, select(0.0, 1.0, soft));
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    var coverage = textureSample(atlas, atlas_sampler, in.uv).r;
    if in.shape.z > 0.5 {
        // How much of this pixel the line covers, across and at the ends.
        let across = clamp(in.shape.y + 0.5 - abs(in.along_across.y), 0.0, 1.0);
        let t = in.along_across.x;
        let along = clamp(min(t, in.shape.x - t) + 0.5, 0.0, 1.0);
        coverage *= across * along;
    }
    return in.color * coverage;
}
