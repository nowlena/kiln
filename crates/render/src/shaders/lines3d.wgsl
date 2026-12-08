// 3D lines (kiln-render, Phase 5; docs/DECISIONS.md D37): world-space
// segments drawn through a camera, a fixed number of pixels wide, with
// anti-aliased edges.
//
// Each endpoint is projected. An endpoint behind the near plane is first
// moved onto it, in clip space, before dividing by w: with kiln's reversed,
// infinite depth (D5) the near plane is where z == w, and points closer
// than it (or behind the camera) have z > w. Then the quad is widened in
// pixels, so the width doesn't change with distance.
//
// This file is reloaded while the program runs (D40).

struct Globals {
    view_proj: mat4x4<f32>,
    // Target size in pixels.
    viewport: vec2<f32>,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var<uniform> globals: Globals;

struct Instance {
    @location(0) a: vec3<f32>,
    @location(1) b: vec3<f32>,
    @location(2) width: f32,
    // sRGB bytes in memory order B, G, R, A.
    @location(3) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    // Premultiplied linear colour.
    @location(0) color: vec4<f32>,
    // Distance along the line from `a`, and across it, in pixels.
    @location(1) along_across: vec2<f32>,
    // x: length in pixels; y: half-width in pixels.
    @location(2) @interpolate(flat) shape: vec2<f32>,
};

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3(2.4));
    return select(high, low, c <= vec3(0.04045));
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, instance: Instance) -> VertexOut {
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    var out: VertexOut;

    var ca = globals.view_proj * vec4(instance.a, 1.0);
    var cb = globals.view_proj * vec4(instance.b, 1.0);
    let da = ca.z - ca.w;
    let db = cb.z - cb.w;
    if da > 0.0 && db > 0.0 {
        // Both ends are closer than the near plane (or behind the camera):
        // nothing to draw. A zero-area quad is never rasterized.
        out.position = vec4(0.0, 0.0, 0.0, 1.0);
        out.color = vec4(0.0);
        out.along_across = vec2(0.0);
        out.shape = vec2(0.0);
        return out;
    }
    if da > 0.0 {
        ca = mix(ca, cb, da / (da - db));
    } else if db > 0.0 {
        cb = mix(cb, ca, db / (db - da));
    }

    // To pixels, measured from the middle of the target (y up).
    let half_view = globals.viewport * 0.5;
    let pa = ca.xy / ca.w * half_view;
    let pb = cb.xy / cb.w * half_view;
    let d = pb - pa;
    let len = length(d);
    let dir = select(vec2(1.0, 0.0), d / len, len > 0.0);
    let normal = vec2(-dir.y, dir.x);

    // Lines thinner than a pixel are drawn a pixel wide but fainter, so
    // they fade instead of breaking up.
    var alpha = instance.color.w;
    var half = instance.width * 0.5;
    if instance.width < 1.0 {
        alpha *= max(instance.width, 0.0);
        half = 0.5;
    }
    // A 1-pixel apron for the soft edge.
    let along = mix(-1.0, len + 1.0, corner.x);
    let across = mix(-(half + 1.0), half + 1.0, corner.y);
    let p = pa + dir * along + normal * across;
    let depth = mix(ca.z / ca.w, cb.z / cb.w, corner.x);
    out.position = vec4(p / half_view, depth, 1.0);

    let rgb = srgb_to_linear(instance.color.zyx);
    out.color = vec4(rgb * alpha, alpha);
    out.along_across = vec2(along, across);
    out.shape = vec2(len, half);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let across = clamp(in.shape.y + 0.5 - abs(in.along_across.y), 0.0, 1.0);
    let t = in.along_across.x;
    let along = clamp(min(t, in.shape.x - t) + 0.5, 0.0, 1.0);
    return in.color * (across * along);
}
