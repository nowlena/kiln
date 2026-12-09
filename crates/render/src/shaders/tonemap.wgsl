// The tonemap pass (kiln-render, Phase 10; docs/DECISIONS.md D78).
//
// The scene is drawn in HDR: light values are linear and may go far above
// 1. A screen shows 0 to 1. This pass squeezes one into the other with a
// curve, one fullscreen triangle, reading the scene's pixel for each
// screen pixel. The target's sRGB format does the final encode.
//
// This file is reloaded while the program runs (D40).

struct Settings {
    // The scene's colours are multiplied by this before the curve.
    exposure: f32,
    // 0: PBR Neutral, 1: ACES (Narkowicz), 2: clamp.
    curve: u32,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var<uniform> settings: Settings;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    // One triangle that covers the screen: (-1,-1), (3,-1), (-1,3).
    let p = vec2(f32((vertex << 1u) & 2u), f32(vertex & 2u)) * 2.0 - 1.0;
    return vec4(p, 0.0, 1.0);
}

// Khronos PBR Neutral: colours below ~0.76 pass through almost unchanged
// (what the artist picked is what shows); only highlights are rolled off
// and desaturated towards white.
fn pbr_neutral(c: vec3<f32>) -> vec3<f32> {
    let start = 0.8 - 0.04;
    let desaturation = 0.15;
    let x = min(c.r, min(c.g, c.b));
    let offset = select(0.04, x - 6.25 * x * x, x < 0.08);
    var color = c - offset;
    let peak = max(color.r, max(color.g, color.b));
    if peak < start {
        return color;
    }
    let d = 1.0 - start;
    let new_peak = 1.0 - d * d / (peak + d - start);
    color *= new_peak / peak;
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    return mix(color, vec3(new_peak), g);
}

// Narkowicz's fit of the ACES film curve: more contrast, shifts hues.
fn aces(c: vec3<f32>) -> vec3<f32> {
    return clamp((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14), vec3(0.0), vec3(1.0));
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let hdr = max(textureLoad(scene, vec2<i32>(position.xy), 0).rgb, vec3(0.0)) * settings.exposure;
    var color: vec3<f32>;
    if settings.curve == 0u {
        color = pbr_neutral(hdr);
    } else if settings.curve == 1u {
        color = aces(hdr);
    } else {
        color = min(hdr, vec3(1.0));
    }
    return vec4(color, 1.0);
}
