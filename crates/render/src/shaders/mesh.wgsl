// Lit meshes (kiln-render, Phase 10; docs/DECISIONS.md D74-D76).
//
// Each draw covers one batch: a mesh and its region of the visible list,
// which the cull pass filled with instance slot numbers. The vertex shader
// looks its instance up through that list and places the vertex with the
// instance's position, rotation and scale. Lighting is one sun (Lambert)
// plus ambient, in linear HDR.
//
// This file is reloaded while the program runs (D40).

struct View {
    view_proj: mat4x4<f32>,
    // Unit vector from the surface towards the sun.
    to_sun: vec3<f32>,
    sun: vec3<f32>,
    ambient: vec3<f32>,
};

// 48 bytes (D75).
struct Instance {
    position: vec3<f32>,
    // sRGB bytes; as a number, 0xAARRGGBB.
    tint: u32,
    rotation: vec4<f32>,
    scale: vec3<f32>,
    // Four 0-1 values: decay, glow, flash, spare.
    values: u32,
};

struct Region {
    // Added to the instance index: 0 where the indirect draw's own
    // first_instance does the job, otherwise where this batch's region
    // starts (D74's fallback).
    first: u32,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> instances: array<Instance>;
@group(0) @binding(2) var<storage, read> visible: array<u32>;
@group(0) @binding(3) var<uniform> region: Region;

struct VertexIn {
    @location(0) position: vec3<f32>,
    // Octahedral, -1 to 1 (D76).
    @location(1) normal: vec2<f32>,
    @location(2) uv: vec2<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    // Linear.
    @location(1) @interpolate(flat) tint: vec3<f32>,
    @location(2) @interpolate(flat) values: vec4<f32>,
};

fn rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    return v + 2.0 * cross(q.xyz, cross(q.xyz, v) + q.w * v);
}

fn decode_normal(e: vec2<f32>) -> vec3<f32> {
    var n = vec3(e, 1.0 - abs(e.x) - abs(e.y));
    let t = max(-n.z, 0.0);
    n.x += select(t, -t, n.x >= 0.0);
    n.y += select(t, -t, n.y >= 0.0);
    return normalize(n);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3(2.4));
    return select(high, low, c <= vec3(0.04045));
}

@vertex
fn vs_main(in: VertexIn, @builtin(instance_index) index: u32) -> VertexOut {
    let instance = instances[visible[region.first + index]];
    let world = instance.position + rotate(instance.rotation, in.position * instance.scale);
    var out: VertexOut;
    out.position = view.view_proj * vec4(world, 1.0);
    // A stretched shape's normals lean the other way: divide by the scale
    // (an axis squashed to 0 counts as nearly 0, not as a division by 0).
    let s = select(instance.scale, vec3(1e-6), instance.scale == vec3(0.0));
    out.normal = rotate(instance.rotation, decode_normal(in.normal) / s);
    out.tint = srgb_to_linear(unpack4x8unorm(instance.tint).zyx);
    out.values = unpack4x8unorm(instance.values);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let n = normalize(in.normal);
    var albedo = in.tint;
    // Decay: the colour drains towards a dark, sickly grey-green.
    let grey = dot(albedo, vec3(0.2126, 0.7152, 0.0722));
    albedo = mix(albedo, vec3(0.10, 0.14, 0.06) * (0.5 + grey), in.values.x);
    let light = view.ambient + view.sun * max(dot(n, view.to_sun), 0.0);
    var color = albedo * light;
    // Glow: its own colour, lit or not, up to 4x (past white: HDR).
    color += in.tint * (in.values.y * 4.0);
    // Flash: towards a bright white.
    color = mix(color, vec3(1.5), in.values.z);
    return vec4(color, 1.0);
}
