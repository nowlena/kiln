// The cull pass (kiln-render, Phase 10; docs/DECISIONS.md D74).
//
// One thread per instance: blend it between the previous tick and the
// latest by the frame's alpha (D112), then is its bounding sphere inside
// the camera's five planes? If so, write the blended instance for the
// vertex shader, append its slot number to its batch's region of the
// visible list and bump that batch's instance count, which the indirect
// draw then reads. 100,000 instances take 2-5 µs; the blend adds 4-17 µs
// to the frame at 100,000 (D112).
//
// This file is reloaded while the program runs (D40).

struct Cull {
    // Left, right, bottom, top, near: unit normals pointing inwards, so
    // dot(n, p) + d is a distance (kiln_math::Frustum).
    planes: array<vec4<f32>, 5>,
    // Instance slots to look at.
    count: u32,
    // 0: the previous tick; 1: the latest (D45).
    alpha: f32,
};

// 48 bytes (D75).
struct Instance {
    position: vec3<f32>,
    tint: u32,
    rotation: vec4<f32>,
    scale: vec3<f32>,
    values: u32,
};

// One per mesh slot.
struct Batch {
    // The mesh's bounding sphere, in its own space. A radius below zero
    // means "no such mesh".
    center: vec3<f32>,
    radius: f32,
    // Where its region of the visible list starts.
    first: u32,
    // Its entry in the indirect draw arguments.
    args: u32,
    // The live mesh's generation: an instance added with an older handle
    // to this slot is skipped (D79). Never 0.
    generation: u32,
};

// wgpu::util::DrawIndexedIndirectArgs.
struct DrawArgs {
    index_count: u32,
    instance_count: atomic<u32>,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
};

@group(0) @binding(0) var<uniform> cull: Cull;
@group(0) @binding(1) var<storage, read> instances: array<Instance>;
// Each instance's mesh: (slot, generation); (0xffffffff, 0) for an empty
// instance slot.
@group(0) @binding(2) var<storage, read> mesh_of: array<vec2<u32>>;
@group(0) @binding(3) var<storage, read> batches: array<Batch>;
@group(0) @binding(4) var<storage, read_write> args: array<DrawArgs>;
@group(0) @binding(5) var<storage, read_write> visible: array<u32>;
// The instances as of the tick before the latest (snapped ones: the same).
@group(0) @binding(6) var<storage, read> previous: array<Instance>;
// The blended instances the vertex shader draws, by slot.
@group(0) @binding(7) var<storage, read_write> drawn: array<Instance>;

// Position and scale in a straight line, rotation the short way round
// (nlerp), the rest from the latest tick: kiln_math::Transform::lerp.
fn blend(a: Instance, b: Instance, t: f32) -> Instance {
    var out = b;
    out.position = mix(a.position, b.position, t);
    out.scale = mix(a.scale, b.scale, t);
    let flip = select(1.0, -1.0, dot(a.rotation, b.rotation) < 0.0);
    let q = mix(a.rotation * flip, b.rotation, t);
    // A zero quaternion (an unwritten slot) stays as it is.
    out.rotation = select(b.rotation, normalize(q), dot(q, q) > 1e-12);
    return out;
}

fn rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    return v + 2.0 * cross(q.xyz, cross(q.xyz, v) + q.w * v);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= cull.count {
        return;
    }
    let mesh = mesh_of[i];
    if mesh.x >= arrayLength(&batches) {
        return;
    }
    let batch = batches[mesh.x];
    if batch.generation != mesh.y {
        return;
    }
    var instance = instances[i];
    if cull.alpha < 1.0 {
        instance = blend(previous[i], instance, cull.alpha);
    }
    let s = abs(instance.scale);
    let radius = batch.radius * max(s.x, max(s.y, s.z));
    // Also false for a hidden instance (scale 0) and a missing mesh.
    if !(radius > 0.0) {
        return;
    }
    let center = instance.position + rotate(instance.rotation, batch.center * instance.scale);
    for (var p = 0; p < 5; p++) {
        let plane = cull.planes[p];
        if dot(plane.xyz, center) + plane.w < -radius {
            return;
        }
    }
    drawn[i] = instance;
    let n = atomicAdd(&args[batch.args].instance_count, 1u);
    visible[batch.first + n] = i;
}
