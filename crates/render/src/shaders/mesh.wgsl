// Lit, textured meshes (kiln-render, Phases 10-11; docs/DECISIONS.md
// D74-D76, D103).
//
// Each draw covers one batch: a mesh and its region of the visible list,
// which the cull pass filled with instance slot numbers. The vertex shader
// looks its instance up through that list and places the vertex with the
// instance's position, rotation and scale. The instance's mesh slot gives
// its batch, whose material says which textures of the bindless array to
// sample (D103). Lighting is one sun (Lambert) plus ambient, in linear HDR;
// Phase 16 brings real lighting.
//
// Normal maps need a tangent frame; the 24-byte vertex (D76) has none, so
// it is built per pixel from the screen-space derivatives of the position
// and the texture coordinates (Schuler, "Normal Mapping Without
// Precomputed Tangents", 2013).
//
// Two fragment entry points: fs_main for opaque materials, fs_mask for
// alpha-tested ones (a `discard` anywhere in a shader can cost opaque
// surfaces their early depth test, so they don't share one).
//
// This file is reloaded while the program runs (D40).

enable wgpu_binding_array;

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

// One per mesh slot (cull.wgsl's Batch); only the material is read here.
struct Batch {
    center: vec3<f32>,
    radius: f32,
    first: u32,
    args: u32,
    generation: u32,
    material: u32,
};

// 80 bytes; MaterialRaw in meshes.rs. Texture fields are indices into the
// bindless array: 0 white, 1 grey (loading; also a flat normal), 2 the
// error checker, 3 and up the game's textures.
struct Material {
    base_color: vec4<f32>,
    emissive: vec3<f32>,
    alpha_cutoff: f32,
    normal_scale: f32,
    occlusion_strength: f32,
    sampler_index: u32,
    flags: u32,
    // Base colour, metallic-roughness, normal, occlusion.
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

@group(1) @binding(0) var textures: binding_array<texture_2d<f32>>;
@group(1) @binding(1) var samplers: binding_array<sampler>;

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
    @location(3) uv: vec2<f32>,
    @location(4) world: vec3<f32>,
    @location(5) @interpolate(flat) material: u32,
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
    // A stretched shape's normals lean the other way: divide by the scale
    // (an axis squashed to 0 counts as nearly 0, not as a division by 0).
    let s = select(instance.scale, vec3(1e-6), instance.scale == vec3(0.0));
    out.normal = rotate(instance.rotation, decode_normal(in.normal) / s);
    out.tint = srgb_to_linear(unpack4x8unorm(instance.tint).zyx);
    out.values = unpack4x8unorm(instance.values);
    out.uv = in.uv;
    out.world = world;
    out.material = batches[mesh_of[slot].x].material;
    return out;
}

// What both fragment entry points work out: the lit colour and alpha.
fn shade(in: VertexOut, front: bool) -> vec4<f32> {
    let m = materials[in.material];
    let s = samplers[m.sampler_index];
    // Derivatives first, in uniform control flow; then each texture is
    // sampled only if the material has it (`textureSampleGrad` may sit
    // in a branch, `textureSample` may not). Untextured materials skip
    // every sample: the textured shader cost them 4-11% of GPU time
    // (D107).
    let duv1 = dpdx(in.uv);
    let duv2 = dpdy(in.uv);
    let dp1 = dpdx(in.world);
    let dp2 = dpdy(in.world);
    var base = vec4(1.0);
    if m.textures.x != 0u {
        base = textureSampleGrad(textures[m.textures.x], s, in.uv, duv1, duv2);
    }
    var tilt = vec2(0.0);
    if m.normal_scale != 0.0 {
        let t = textureSampleGrad(textures[m.textures.z], s, in.uv, duv1, duv2).xy;
        tilt = (t * 2.0 - 1.0) * m.normal_scale;
    }
    var occlusion = 1.0;
    if m.textures.w != 0u {
        occlusion = textureSampleGrad(textures[m.textures.w], s, in.uv, duv1, duv2).r;
    }
    var emissive = m.emissive;
    if m.emissive_texture != 0u {
        emissive *= textureSampleGrad(textures[m.emissive_texture], s, in.uv, duv1, duv2).rgb;
    }

    // The tangent frame from derivatives; with no usable texture
    // coordinates (all equal) the plain normal stays.
    // A double-sided surface seen from behind faces the other way.
    var n = normalize(in.normal);
    n = select(-n, n, front);
    let dp2perp = cross(dp2, n);
    let dp1perp = cross(n, dp1);
    let t = dp2perp * duv1.x + dp1perp * duv2.x;
    let b = dp2perp * duv1.y + dp1perp * duv2.y;
    let len2 = max(dot(t, t), dot(b, b));
    let z = sqrt(max(1.0 - dot(tilt, tilt), 0.0));
    let mapped = (t * tilt.x + b * tilt.y) * inverseSqrt(max(len2, 1e-30)) + n * z;
    n = select(n, normalize(mapped), len2 > 0.0 && m.normal_scale != 0.0);

    var albedo = in.tint * m.base_color.rgb * base.rgb;
    // Decay: the colour drains towards a dark, sickly grey-green.
    let grey = dot(albedo, vec3(0.2126, 0.7152, 0.0722));
    albedo = mix(albedo, vec3(0.10, 0.14, 0.06) * (0.5 + grey), in.values.x);
    let ambient = view.ambient * mix(1.0, occlusion, m.occlusion_strength);
    let light = ambient + view.sun * max(dot(n, view.to_sun), 0.0);
    var color = albedo * light + emissive;
    // Glow: its own colour, lit or not, up to 4x (past white: HDR).
    color += in.tint * (in.values.y * 4.0);
    // Flash: towards a bright white.
    color = mix(color, vec3(1.5), in.values.z);
    return vec4(color, m.base_color.a * base.a);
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
