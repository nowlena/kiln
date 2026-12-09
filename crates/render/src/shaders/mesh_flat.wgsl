// Lit meshes without textures (kiln-render, Phase 11; D103): for GPUs
// with no bindless texture arrays (OpenGL). The same vertex shader as
// mesh.wgsl, drawn with each material's colours alone: base colour,
// emissive, alpha cutoff.
//
// This file is reloaded while the program runs (D40).

struct View {
    view_proj: mat4x4<f32>,
    to_sun: vec3<f32>,
    sun: vec3<f32>,
    ambient: vec3<f32>,
};

struct Instance {
    position: vec3<f32>,
    tint: u32,
    rotation: vec4<f32>,
    scale: vec3<f32>,
    values: u32,
};

struct Region {
    first: u32,
};

struct Batch {
    center: vec3<f32>,
    radius: f32,
    first: u32,
    args: u32,
    generation: u32,
    material: u32,
};

// As mesh.wgsl's.
struct Material {
    base_color: vec4<f32>,
    emissive: vec3<f32>,
    alpha_cutoff: f32,
    normal_scale: f32,
    occlusion_strength: f32,
    sampler_index: u32,
    flags: u32,
    textures: vec4<u32>,
    emissive_texture: u32,
    metallic: f32,
    roughness: f32,
    pad: u32,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> instances: array<Instance>;
@group(0) @binding(2) var<storage, read> visible: array<u32>;
@group(0) @binding(3) var<uniform> region: Region;
@group(0) @binding(4) var<storage, read> materials: array<Material>;
@group(0) @binding(5) var<storage, read> mesh_of: array<vec2<u32>>;
@group(0) @binding(6) var<storage, read> batches: array<Batch>;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) uv: vec2<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) @interpolate(flat) tint: vec3<f32>,
    @location(2) @interpolate(flat) values: vec4<f32>,
    @location(3) @interpolate(flat) material: u32,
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
    let slot = visible[region.first + index];
    let instance = instances[slot];
    let world = instance.position + rotate(instance.rotation, in.position * instance.scale);
    var out: VertexOut;
    out.position = view.view_proj * vec4(world, 1.0);
    let s = select(instance.scale, vec3(1e-6), instance.scale == vec3(0.0));
    out.normal = rotate(instance.rotation, decode_normal(in.normal) / s);
    out.tint = srgb_to_linear(unpack4x8unorm(instance.tint).zyx);
    out.values = unpack4x8unorm(instance.values);
    out.material = batches[mesh_of[slot].x].material;
    return out;
}

fn shade(in: VertexOut, front: bool) -> vec4<f32> {
    let m = materials[in.material];
    // A double-sided surface seen from behind faces the other way.
    var n = normalize(in.normal);
    n = select(-n, n, front);
    var albedo = in.tint * m.base_color.rgb;
    let grey = dot(albedo, vec3(0.2126, 0.7152, 0.0722));
    albedo = mix(albedo, vec3(0.10, 0.14, 0.06) * (0.5 + grey), in.values.x);
    let light = view.ambient + view.sun * max(dot(n, view.to_sun), 0.0);
    var color = albedo * light + m.emissive;
    color += in.tint * (in.values.y * 4.0);
    color = mix(color, vec3(1.5), in.values.z);
    return vec4(color, m.base_color.a);
}

@fragment
fn fs_main(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return vec4(shade(in, front).rgb, 1.0);
}

@fragment
fn fs_mask(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shade(in, front);
    if c.a < materials[in.material].alpha_cutoff {
        discard;
    }
    return vec4(c.rgb, 1.0);
}
