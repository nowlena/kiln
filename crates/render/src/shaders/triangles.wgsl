// Instanced triangles (kiln-render, Phase 4). One draw call draws every
// triangle: the vertex shader builds each one from its instance data.
//
// Coordinates are "view units": y runs from -1 (bottom) to 1 (top), x from
// -aspect to +aspect, so shapes keep their proportions in any window.
// Colours are linear; the sRGB target encodes them for the screen.

struct Globals {
    // Multiplies view units into clip space: (1 / aspect, 1).
    scale: vec2<f32>,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var<uniform> globals: Globals;

struct Instance {
    @location(0) center: vec2<f32>,
    // x: distance from the centre to each corner; y: rotation in radians.
    @location(1) size_rotation: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

// An equilateral triangle of radius 1, pointing up.
const CORNERS = array<vec2<f32>, 3>(
    vec2(0.0, 1.0),
    vec2(-0.8660254, -0.5),
    vec2(0.8660254, -0.5),
);

@vertex
fn vs_main(@builtin(vertex_index) corner: u32, instance: Instance) -> VertexOut {
    let c = cos(instance.size_rotation.y);
    let s = sin(instance.size_rotation.y);
    let p = CORNERS[corner] * instance.size_rotation.x;
    let rotated = vec2(p.x * c - p.y * s, p.x * s + p.y * c);
    var out: VertexOut;
    out.position = vec4((instance.center + rotated) * globals.scale, 0.0, 1.0);
    out.color = instance.color;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return in.color;
}
