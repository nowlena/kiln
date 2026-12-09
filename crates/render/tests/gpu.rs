//! Headless GPU tests: draw into an offscreen target, read the pixels back,
//! check them exactly.
//!
//! They need a GPU, but a software one is enough (llvmpipe on Linux, WARP
//! on Windows). On a machine with none at all they print a note and pass,
//! unless `KILN_REQUIRE_GPU=1` is set (CI sets it), when they fail.
//!
//! A plain program, not the test framework (`harness = false`): it runs
//! the tests one after another on one GPU, printing each name before it
//! starts, and closes the GPU before it exits. CI once saw this program
//! die of a segfault inside the driver (llvmpipe, Phase 7's push, never
//! reproduced in 500 runs here), with no way to tell which test was
//! running. The framework ran the tests on several threads at once and
//! left its shared GPU open at exit, both known ways to trip llvmpipe.
//! Now a crash names its test, and nothing is left running at exit. The
//! tests take 0.5 s either way.
//!
//! `cargo test -p kiln-render --test gpu -- text` runs the tests whose
//! names contain "text".

use kiln_core::Name;
use kiln_format::texture::TexelFormat;
use kiln_format::{AlignedBytes, BakedFile};
use kiln_math::{Color, Frustum, LinearRgba, Mat4, Quat, Rng, Vec2, Vec3};
use kiln_render::{
    AlphaMode, Blend, Canvas, CanvasRenderer, Effects, FrameEncoder, Gpu, GpuTimer, Instance,
    Instances, Light, LineRenderer, Lines3d, Material, Materials, MeshData, MeshRenderer,
    MeshStats, Meshes, Offscreen, Pass, RenderError, SceneTargets, TextureHandle, Textures,
    Tonemap, Triangle, TriangleRenderer,
};
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// A test that draws: it gets the shared GPU.
type GpuTest = fn(&Gpu);

/// Every test, by name. The shader check needs no GPU.
const TESTS: &[(&str, GpuTest)] = &[
    (
        "clears_every_pixel_to_the_exact_colour",
        clears_every_pixel_to_the_exact_colour,
    ),
    (
        "linear_colours_are_encoded_to_srgb",
        linear_colours_are_encoded_to_srgb,
    ),
    (
        "a_triangle_lands_where_expected_pointing_up",
        a_triangle_lands_where_expected_pointing_up,
    ),
    (
        "rotation_turns_counter_clockwise",
        rotation_turns_counter_clockwise,
    ),
    (
        "shapes_keep_their_proportions_in_a_wide_target",
        shapes_keep_their_proportions_in_a_wide_target,
    ),
    (
        "later_triangles_draw_on_top_and_the_buffer_grows",
        later_triangles_draw_on_top_and_the_buffer_grows,
    ),
    (
        "ten_thousand_triangles_in_one_draw",
        ten_thousand_triangles_in_one_draw,
    ),
    (
        "a_rect_covers_exactly_its_pixels",
        a_rect_covers_exactly_its_pixels,
    ),
    ("text_matches_the_font_bitmap", text_matches_the_font_bitmap),
    (
        "a_one_pixel_line_is_crisp_across_and_soft_at_the_ends",
        a_one_pixel_line_is_crisp_across_and_soft_at_the_ends,
    ),
    (
        "draw_order_is_kept_across_rects_lines_and_text",
        draw_order_is_kept_across_rects_lines_and_text,
    ),
    ("alpha_blends_in_linear_space", alpha_blends_in_linear_space),
    (
        "several_draws_and_passes_in_one_frame",
        several_draws_and_passes_in_one_frame,
    ),
    (
        "lines_3d_project_and_clip_at_the_near_plane",
        lines_3d_project_and_clip_at_the_near_plane,
    ),
    (
        "the_tonemap_brings_the_scene_to_the_screen",
        the_tonemap_brings_the_scene_to_the_screen,
    ),
    (
        "lines_draw_into_the_scene_with_and_without_msaa",
        lines_draw_into_the_scene_with_and_without_msaa,
    ),
    (
        "a_lit_cube_hides_what_is_behind_it",
        a_lit_cube_hides_what_is_behind_it,
    ),
    ("instances_follow_their_store", instances_follow_their_store),
    (
        "instances_blend_between_ticks",
        instances_blend_between_ticks,
    ),
    (
        "meshes_are_added_replaced_and_removed",
        meshes_are_added_replaced_and_removed,
    ),
    (
        "the_gpu_culls_what_the_cpu_frustum_would",
        the_gpu_culls_what_the_cpu_frustum_would,
    ),
    (
        "batch_by_batch_draws_the_same_picture",
        batch_by_batch_draws_the_same_picture,
    ),
    (
        "effect_values_change_the_look",
        effect_values_change_the_look,
    ),
    (
        "handles_survive_a_new_renderer_after_a_removal",
        handles_survive_a_new_renderer_after_a_removal,
    ),
    (
        "two_renderers_share_one_store",
        two_renderers_share_one_store,
    ),
    (
        "materials_colour_and_texture_meshes",
        materials_colour_and_texture_meshes,
    ),
    (
        "alpha_tested_and_two_sided_materials",
        alpha_tested_and_two_sided_materials,
    ),
    (
        "the_texture_array_grows_past_its_start",
        the_texture_array_grows_past_its_start,
    ),
    (
        "block_compressed_textures_upload_every_level",
        block_compressed_textures_upload_every_level,
    ),
    (
        "the_gpu_timer_reports_frame_times",
        the_gpu_timer_reports_frame_times,
    ),
    (
        "frames_on_several_threads_at_once",
        frames_on_several_threads_at_once,
    ),
    (
        "a_lost_gpu_is_rebuilt_and_draws_again",
        a_lost_gpu_is_rebuilt_and_draws_again,
    ),
];

fn main() {
    // Arguments not starting with '-' filter by name, as libtest's do;
    // flags (`--quiet`, `--nocapture`, `--test-threads 1`) are ignored.
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-') && !a.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    let wanted =
        |name: &str| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str()));
    let mut failed: Vec<&str> = Vec::new();
    let mut ran = 0;
    let mut run = |name: &'static str, f: &mut dyn FnMut()| {
        if !wanted(name) {
            return;
        }
        // Printed before it starts, so a crash shows which test it was.
        eprint!("gpu: {name} ... ");
        let _ = std::io::stderr().flush();
        ran += 1;
        if catch_unwind(AssertUnwindSafe(f)).is_ok() {
            eprintln!("ok");
        } else {
            eprintln!("FAILED");
            failed.push(name);
        }
    };
    run(
        "every_shader_file_is_valid_wgsl",
        &mut every_shader_file_is_valid_wgsl,
    );
    match Gpu::headless() {
        Ok(gpu) => {
            eprintln!("gpu: on {}", gpu.info());
            for &(name, test) in TESTS {
                run(name, &mut || {
                    test(&gpu);
                    // Nothing left running when the next test starts.
                    gpu.wait_idle();
                });
            }
            gpu.wait_idle();
            // The GPU closes here, before the program exits.
            drop(gpu);
        }
        Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
            eprintln!("gpu: skipping the GPU tests: {e}");
        }
        Err(e) => {
            eprintln!("gpu: KILN_REQUIRE_GPU is set, but {e}");
            std::process::exit(1);
        }
    }
    if failed.is_empty() {
        eprintln!("gpu: ok ({ran} tests)");
    } else {
        eprintln!(
            "gpu: {} of {ran} FAILED: {}",
            failed.len(),
            failed.join(", ")
        );
        std::process::exit(1);
    }
}

const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// One frame into `target`: clears it to `clear`, lets `draw` record into
/// the pass, submits, and returns the RGBA bytes.
fn frame(
    gpu: &Gpu,
    target: &Offscreen,
    clear: [f32; 4],
    draw: impl FnOnce(&mut Pass<'_>),
) -> Vec<u8> {
    let mut f = FrameEncoder::new(gpu, None);
    {
        let mut pass = f.pass(target.target(), Some(LinearRgba::from(clear)), "test");
        draw(&mut pass);
    }
    f.submit();
    let mut pixels = Vec::new();
    target.read_pixels(gpu, &mut pixels);
    let (w, h) = target.size();
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    pixels
}

/// Renders `triangles` over `clear` into a `w` × `h` target; returns the
/// RGBA bytes.
fn render(gpu: &Gpu, w: u32, h: u32, clear: [f32; 4], triangles: &[Triangle]) -> Vec<u8> {
    let target = Offscreen::new(gpu, w, h);
    let mut r = TriangleRenderer::new(gpu, target.format(), 4);
    frame(gpu, &target, clear, |pass| r.draw(pass, triangles))
}

/// Draws `canvas` over black into a `w` × `h` target.
fn render_canvas(gpu: &Gpu, w: u32, h: u32, canvas: &Canvas) -> Vec<u8> {
    let target = Offscreen::new(gpu, w, h);
    let mut r = CanvasRenderer::new(gpu, target.format(), 16);
    frame(gpu, &target, BLACK, |pass| r.draw(pass, canvas))
}

/// The pixel at column `x`, row `y` (row 0 is the top).
/// One frame the way a game's goes (D78, D82): `draw` records into the
/// HDR scene pass, cleared to `clear`; the tonemap brings it to `target`;
/// returns the RGBA bytes.
fn scene_frame(
    gpu: &Gpu,
    target: &Offscreen,
    scene: &mut SceneTargets,
    clear: [f32; 4],
    draw: impl FnOnce(&mut Pass<'_>),
) -> Vec<u8> {
    let (w, h) = target.size();
    scene.resize(gpu, w, h);
    let mut f = FrameEncoder::new(gpu, None);
    {
        let mut pass = f.pass(scene.target(), Some(LinearRgba::from(clear)), "scene");
        draw(&mut pass);
    }
    {
        let mut pass = f.pass(target.target(), None, "tonemap");
        scene.tonemap(&mut pass);
    }
    f.submit();
    let mut pixels = Vec::new();
    target.read_pixels(gpu, &mut pixels);
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    pixels
}

fn px(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    pixels[i..i + 4].try_into().unwrap()
}

fn clears_every_pixel_to_the_exact_colour(gpu: &Gpu) {
    let pixels = render(gpu, 33, 17, [1.0, 0.0, 1.0, 1.0], &[]);
    assert!(pixels.chunks(4).all(|p| p == [255, 0, 255, 255]));
}

fn linear_colours_are_encoded_to_srgb(gpu: &Gpu) {
    // Linear 0.5 is sRGB 0.7354, which is byte 187.5: the GPU may round
    // either way.
    let pixels = render(gpu, 4, 4, [0.5, 0.5, 0.5, 1.0], &[]);
    let p = px(&pixels, 4, 1, 1);
    assert!((187..=188).contains(&p[0]), "{p:?}");
    assert_eq!(p[3], 255);
}

/// A 64 × 64 target is 2 view units tall: 32 pixels per unit, centre at
/// pixel (32, 32), and +y is up (smaller rows).
fn a_triangle_lands_where_expected_pointing_up(gpu: &Gpu) {
    let t = Triangle {
        center: [0.0, 0.0],
        size: 0.5, // apex at y = 0.5 (row 16), base at y = -0.25 (row 40)
        rotation: 0.0,
        color: GREEN,
    };
    let p = render(gpu, 64, 64, BLACK, &[t]);
    let green = [0, 255, 0, 255];
    let black = [0, 0, 0, 255];
    assert_eq!(px(&p, 64, 32, 32), green, "centre");
    assert_eq!(px(&p, 64, 32, 20), green, "just below the apex");
    assert_eq!(px(&p, 64, 32, 12), black, "above the apex");
    assert_eq!(px(&p, 64, 32, 44), black, "below the base");
    // The bottom-left corner is at view (-0.433, -0.25): pixel (18.1, 40).
    assert_eq!(px(&p, 64, 20, 38), green, "near the bottom-left corner");
    assert_eq!(px(&p, 64, 16, 38), black, "outside the left edge");
    assert_eq!(px(&p, 64, 18, 20), black, "left of the apex");
    // Corners of the target are untouched.
    for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
        assert_eq!(px(&p, 64, x, y), black);
    }
    // The shape is symmetric about the vertical axis.
    for y in 0..64 {
        for x in 0..32 {
            assert_eq!(px(&p, 64, x, y), px(&p, 64, 63 - x, y), "({x}, {y})");
        }
    }
}

fn rotation_turns_counter_clockwise(gpu: &Gpu) {
    let down = Triangle {
        size: 0.5,
        rotation: std::f32::consts::PI,
        color: GREEN,
        ..Default::default()
    };
    let p = render(gpu, 64, 64, BLACK, &[down]);
    assert_eq!(
        px(&p, 64, 32, 44),
        [0, 255, 0, 255],
        "the apex now points down"
    );
    assert_eq!(px(&p, 64, 32, 20), [0, 0, 0, 255]);
    // A quarter turn counter-clockwise points the apex left.
    let left = Triangle {
        size: 0.5,
        rotation: std::f32::consts::FRAC_PI_2,
        color: GREEN,
        ..Default::default()
    };
    let p = render(gpu, 64, 64, BLACK, &[left]);
    assert_eq!(px(&p, 64, 20, 32), [0, 255, 0, 255], "the apex points left");
    assert_eq!(px(&p, 64, 44, 32), [0, 0, 0, 255]);
}

/// A 128 × 64 target has aspect 2: x runs from -2 to 2 view units, still
/// 32 pixels per unit. A triangle there is pixel for pixel the same shape
/// as in a square target.
fn shapes_keep_their_proportions_in_a_wide_target(gpu: &Gpu) {
    let t = Triangle {
        size: 0.4,
        rotation: 0.3,
        color: GREEN,
        ..Default::default()
    };
    let square = render(gpu, 64, 64, BLACK, &[t]);
    // 2.5 units right of centre: pixel column 64 + 2.5 * 32 = 144 is off
    // the target, so use 1.5 units: column 112, 80 pixels right of where the
    // square target's centre (32) is.
    let wide = render(
        gpu,
        128,
        64,
        BLACK,
        &[Triangle {
            center: [1.5, 0.0],
            ..t
        }],
    );
    let mut covered = 0;
    for y in 0..64 {
        for x in 8..48 {
            assert_eq!(
                px(&square, 64, x, y),
                px(&wide, 128, x + 80, y),
                "({x}, {y})"
            );
            covered += u32::from(px(&square, 64, x, y)[1] == 255);
        }
    }
    // About the triangle's area: 1.3 × 0.4² units² × 32² pixels per unit².
    assert!((200..=230).contains(&covered), "{covered} pixels");
    assert_eq!(
        px(&wide, 128, 32, 32),
        [0, 0, 0, 255],
        "nothing at the centre"
    );
}

fn later_triangles_draw_on_top_and_the_buffer_grows(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let mut r = TriangleRenderer::new(gpu, target.format(), 1);
    let under = Triangle {
        size: 0.8,
        color: GREEN,
        ..Default::default()
    };
    let over = Triangle {
        size: 0.3,
        color: BLUE,
        ..Default::default()
    };
    let corner = Triangle {
        center: [-0.8, 0.8],
        size: 0.1,
        color: BLUE,
        ..Default::default()
    };
    let p = frame(gpu, &target, BLACK, |pass| {
        r.draw(pass, &[under, over, corner])
    });
    assert!(r.capacity() >= 3);
    assert_eq!(px(&p, 64, 32, 32), [0, 0, 255, 255], "blue over green");
    // `under`'s base is at y = -0.4 (row 44.8), `over`'s at -0.15 (36.8).
    assert_eq!(px(&p, 64, 32, 42), [0, 255, 0, 255], "green around it");
    assert_eq!(px(&p, 64, 6, 6), [0, 0, 255, 255], "the third triangle");

    // A second frame on the same renderer replaces the first.
    let p = frame(gpu, &target, BLACK, |pass| r.draw(pass, &[]));
    assert!(p.chunks(4).all(|c| c == [0, 0, 0, 255]));
}

fn ten_thousand_triangles_in_one_draw(gpu: &Gpu) {
    // A 100 × 100 grid of tiny triangles, one per 4 × 4 pixel cell of a
    // 400 × 400 target.
    let mut ts = Vec::with_capacity(10_000);
    for i in 0..10_000u32 {
        let (cx, cy) = (i % 100, i / 100);
        ts.push(Triangle {
            center: [
                (cx as f32 + 0.5) / 50.0 - 1.0,
                1.0 - (cy as f32 + 0.5) / 50.0,
            ],
            size: 0.008, // 1.6 pixels: covers the cell's centre pixel
            rotation: 0.0,
            color: GREEN,
        });
    }
    let p = render(gpu, 400, 400, BLACK, &ts);
    for cy in 0..100 {
        for cx in 0..100 {
            assert_eq!(
                px(&p, 400, cx * 4 + 2, cy * 4 + 2),
                [0, 255, 0, 255],
                "cell ({cx}, {cy})"
            );
        }
    }
}

// ---- Phase 5: the 2D canvas, 3D lines, GPU timing.

const WHITE_PX: [u8; 4] = [255, 255, 255, 255];
const BLACK_PX: [u8; 4] = [0, 0, 0, 255];

/// A rect with whole-pixel edges covers exactly its pixels, on every GPU
/// (D37), and nothing else.
fn a_rect_covers_exactly_its_pixels(gpu: &Gpu) {
    let mut c = Canvas::new();
    c.rect(Vec2::new(3.0, 5.0), Vec2::new(7.0, 4.0), Color::WHITE);
    let p = render_canvas(gpu, 16, 16, &c);
    for y in 0..16 {
        for x in 0..16 {
            let inside = (3..10).contains(&x) && (5..9).contains(&y);
            let want = if inside { WHITE_PX } else { BLACK_PX };
            assert_eq!(px(&p, 16, x, y), want, "({x}, {y})");
        }
    }
}

/// Text comes out pixel for pixel as the font's bitmap, at scale 1 and 3.
fn text_matches_the_font_bitmap(gpu: &Gpu) {
    // 'T' in Spleen 5x8: a five-pixel bar on row 1, then a stem in column 2.
    let rows: [u8; 8] = [0x00, 0xF8, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00];
    for scale in [1u32, 3] {
        let mut c = Canvas::new();
        let end = c.text(Vec2::new(2.0, 1.0), scale, Color::WHITE, "T");
        assert_eq!(end.x, 2.0 + 6.0 * scale as f32);
        let p = render_canvas(gpu, 24, 32, &c);
        for y in 0..32u32 {
            for x in 0..24u32 {
                let (gx, gy) = (
                    (x as i64 - 2).div_euclid(scale as i64),
                    (y as i64 - 1).div_euclid(scale as i64),
                );
                let ink = (0..8).contains(&gx)
                    && (0..8).contains(&gy)
                    && gx < 6
                    && rows[gy as usize] & (0x80 >> gx) != 0;
                let want = if ink { WHITE_PX } else { BLACK_PX };
                assert_eq!(px(&p, 24, x, y), want, "scale {scale}, ({x}, {y})");
            }
        }
    }
}

/// A 1-pixel line along a row of pixel centres covers that row fully and
/// leaves the rows beside it untouched; its ends are softened.
fn a_one_pixel_line_is_crisp_across_and_soft_at_the_ends(gpu: &Gpu) {
    let mut c = Canvas::new();
    c.line(
        Vec2::new(4.0, 10.5),
        Vec2::new(28.0, 10.5),
        1.0,
        Color::WHITE,
    );
    let p = render_canvas(gpu, 32, 20, &c);
    for x in 5..27 {
        assert_eq!(px(&p, 32, x, 10), WHITE_PX, "on the line at x = {x}");
        assert_eq!(px(&p, 32, x, 9), BLACK_PX, "above, x = {x}");
        assert_eq!(px(&p, 32, x, 11), BLACK_PX, "below, x = {x}");
    }
    // Pixel 4's centre (4.5) is half a pixel past the start: full; pixel 3's
    // (3.5) is half a pixel before it: coverage 0.
    assert_eq!(px(&p, 32, 3, 10), BLACK_PX);
    // A diagonal line has partly covered pixels: anti-aliased.
    let mut c = Canvas::new();
    c.line(
        Vec2::new(2.0, 2.0),
        Vec2::new(30.0, 17.0),
        1.5,
        Color::WHITE,
    );
    let p = render_canvas(gpu, 32, 20, &c);
    let partial = p.chunks(4).filter(|q| q[0] > 0 && q[0] < 255).count();
    assert!(partial > 20, "only {partial} partly covered pixels");
}

/// Later primitives draw over earlier ones, whatever their kind: one draw
/// keeps the order (D37).
fn draw_order_is_kept_across_rects_lines_and_text(gpu: &Gpu) {
    let mut c = Canvas::new();
    c.rect(Vec2::new(0.0, 0.0), Vec2::new(16.0, 16.0), Color::RED);
    c.line(Vec2::new(0.0, 8.5), Vec2::new(16.0, 8.5), 3.0, Color::GREEN);
    c.rect(Vec2::new(6.0, 0.0), Vec2::new(4.0, 16.0), Color::BLUE);
    let p = render_canvas(gpu, 16, 16, &c);
    assert_eq!(px(&p, 16, 1, 1), [255, 0, 0, 255], "red underneath");
    assert_eq!(px(&p, 16, 1, 8), [0, 255, 0, 255], "the line over the red");
    assert_eq!(px(&p, 16, 7, 8), [0, 0, 255, 255], "blue over the line");
}

/// Straight alpha in, premultiplied blending: half-transparent white over
/// black is linear 0.5, sRGB 188.
fn alpha_blends_in_linear_space(gpu: &Gpu) {
    let mut c = Canvas::new();
    c.rect(
        Vec2::ZERO,
        Vec2::new(4.0, 4.0),
        Color::WHITE.with_alpha(128),
    );
    let p = render_canvas(gpu, 4, 4, &c);
    let q = px(&p, 4, 1, 1);
    assert!((186..=189).contains(&q[0]), "{q:?}");
    assert_eq!((q[0], q[1]), (q[1], q[2]));
}

/// Several draws and passes in one frame each keep their own data: uploads
/// don't overwrite each other.
fn several_draws_and_passes_in_one_frame(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 16, 16);
    let mut r = CanvasRenderer::new(gpu, target.format(), 1);
    let (mut a, mut b, mut d) = (Canvas::new(), Canvas::new(), Canvas::new());
    a.rect(Vec2::new(0.0, 0.0), Vec2::new(4.0, 4.0), Color::RED);
    b.rect(Vec2::new(4.0, 0.0), Vec2::new(4.0, 4.0), Color::GREEN);
    // Many primitives: the instance buffer (room for 1) grows mid-frame.
    for i in 0..100 {
        d.rect(
            Vec2::new(8.0, 8.0),
            Vec2::new(1.0 + (i % 4) as f32, 4.0),
            Color::BLUE,
        );
    }
    let mut f = FrameEncoder::new(gpu, None);
    {
        let mut pass = f.pass(target.target(), Some(LinearRgba::BLACK), "first");
        r.draw(&mut pass, &a);
        r.draw(&mut pass, &b);
    }
    {
        let mut pass = f.pass(target.target(), None, "second");
        r.draw(&mut pass, &d);
    }
    f.submit();
    let mut p = Vec::new();
    target.read_pixels(gpu, &mut p);
    assert_eq!(px(&p, 16, 1, 1), [255, 0, 0, 255]);
    assert_eq!(px(&p, 16, 5, 1), [0, 255, 0, 255]);
    assert_eq!(px(&p, 16, 9, 9), [0, 0, 255, 255]);
    assert_eq!(px(&p, 16, 13, 13), BLACK_PX);
}

/// A 3D line through the camera's view lands where the projection says;
/// a line partly behind the camera is cut at the near plane instead of
/// flipping across the screen; one wholly behind draws nothing.
fn lines_3d_project_and_clip_at_the_near_plane(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let mut r = LineRenderer::new(gpu, target.format(), 4);
    let proj = Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1);
    let view = Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
    let vp = proj * view;
    let mut lines = Lines3d::new();
    // Horizontal, through the middle of the view.
    lines.line(
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        3.0,
        Color::WHITE,
    );
    let p = frame(gpu, &target, BLACK, |pass| r.draw(pass, &lines, &vp));
    // 90° field of view: at distance 5, x = ±1 is ±0.2 of the half-width.
    assert_eq!(px(&p, 64, 32, 32)[0], 255, "the middle");
    assert_eq!(px(&p, 64, 36, 32)[0], 255, "x = 0.6 → pixel 38");
    assert_eq!(px(&p, 64, 32, 28)[0], 0, "above the line");
    assert_eq!(px(&p, 64, 45, 32)[0], 0, "past its end");

    // From behind the camera (z = 10) to in front of it (z = 0), off to the
    // side: only the visible part draws, down the right half of the screen.
    lines.clear();
    lines.line(
        Vec3::new(1.0, 0.0, 10.0),
        Vec3::new(1.0, 0.0, 0.0),
        2.0,
        Color::WHITE,
    );
    let p = frame(gpu, &target, BLACK, |pass| r.draw(pass, &lines, &vp));
    let lit = |x0: u32, x1: u32| {
        (x0..x1)
            .map(|x| u32::from(px(&p, 64, x, 32)[0] > 0))
            .sum::<u32>()
    };
    assert!(lit(0, 30) == 0, "nothing on the left: no wrap-around");
    assert!(
        lit(38, 64) > 10,
        "the visible part, running off to the right"
    );

    // Entirely behind the camera: nothing.
    lines.clear();
    lines.line(
        Vec3::new(-1.0, 0.0, 6.0),
        Vec3::new(1.0, 0.0, 9.0),
        2.0,
        Color::WHITE,
    );
    let p = frame(gpu, &target, BLACK, |pass| r.draw(pass, &lines, &vp));
    assert!(p.chunks(4).all(|q| q == BLACK_PX));
}

/// With a GpuTimer, frame times arrive a frame or two later, and nothing
/// waits for them.
fn the_gpu_timer_reports_frame_times(gpu: &Gpu) {
    let mut timer = GpuTimer::new(gpu);
    if !gpu.can_time_gpu() {
        assert!(!timer.enabled());
        return;
    }
    // D90 (R12): the start-up sync found the clock gap.
    assert!(timer.clock_gap_us().is_some(), "no start-up clock sync");
    let target = Offscreen::new(gpu, 64, 64);
    let mut r = CanvasRenderer::new(gpu, target.format(), 16);
    let mut c = Canvas::new();
    c.rect(Vec2::ZERO, Vec2::new(64.0, 64.0), Color::GREEN);
    for _ in 0..6 {
        let mut f = FrameEncoder::new(gpu, Some(&mut timer));
        {
            let mut pass = f.pass(target.target(), Some(LinearRgba::BLACK), "timed");
            r.draw(&mut pass, &c);
        }
        f.submit();
        gpu.wait_idle();
    }
    let us = timer.last_frame_us().expect("no GPU time after 6 frames");
    assert!(us > 0.0 && us < 100_000.0, "{us} µs");

    // Frames submitted faster than the GPU runs them: some go untimed, and
    // results that arrive late are still read correctly.
    for passes in [1, 2, 3, 0, 2].into_iter().cycle().take(60) {
        let mut f = FrameEncoder::new(gpu, Some(&mut timer));
        for _ in 0..passes {
            let mut pass = f.pass(target.target(), Some(LinearRgba::BLACK), "burst");
            r.draw(&mut pass, &c);
        }
        f.submit();
    }
    gpu.wait_idle();
    let f = FrameEncoder::new(gpu, Some(&mut timer));
    f.submit();
    assert!(timer.last_frame_us().is_some());
}

// ---- Shaders (D40): no GPU needed.

/// Every `.wgsl` file in the repository parses and validates, so a broken
/// shader fails `cargo test` instead of the game. Walks the whole workspace,
/// so games' shaders are checked too.
fn every_shader_file_is_valid_wgsl() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() {
                if name != "target" && name != ".git" && name != ".toolchains" {
                    walk(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "wgsl") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    walk(&root, &mut files);
    assert!(files.len() >= 3, "found only {files:?}");
    let mut failures = String::new();
    for f in &files {
        let source = std::fs::read_to_string(f).unwrap();
        let name = f.display().to_string();
        let module = match naga::front::wgsl::parse_str(&source) {
            Ok(m) => m,
            Err(e) => {
                failures += &e.emit_to_string_with_path(&source, &name);
                continue;
            }
        };
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        if let Err(e) = validator.validate(&module) {
            failures += &e.emit_to_string_with_path(&source, &name);
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

/// Frames built on several threads at once each get their own staging
/// belt, so their uploads never get mixed up or reused too early.
/// D78: the scene is HDR; the tonemap pass maps it into the screen's 0-1.
fn the_tonemap_brings_the_scene_to_the_screen(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 16, 8);
    for msaa in [false, true] {
        let mut scene = SceneTargets::new(gpu, target.format(), msaa);
        assert!(scene.format().has_depth());
        assert_eq!(scene.size(), (0, 0));
        let every = |p: &[u8], what: &str, ok: &dyn Fn([u8; 4]) -> bool| {
            let first = px(p, 16, 0, 0);
            assert!(ok(first), "{what} (msaa {msaa}): {first:?}");
            assert!(p.chunks(4).all(|c| c == first), "{what}: not uniform");
        };

        // Clamp: values pass through and are cut at 1. Blue is 4.0 in the
        // scene, which only an HDR target can hold.
        scene.set_tonemapping(gpu, Tonemap::Clamp, 1.0);
        let p = scene_frame(gpu, &target, &mut scene, [0.5, 0.25, 4.0, 1.0], |_| {});
        every(&p, "clamp", &|c| {
            (187..=188).contains(&c[0]) && (136..=137).contains(&c[1]) && c[2] == 255 && c[3] == 255
        });
        // Exposure multiplies first: 0.25 x 2 = 0.5.
        scene.set_tonemapping(gpu, Tonemap::Clamp, 2.0);
        assert_eq!(scene.tonemapping(), (Tonemap::Clamp, 2.0));
        let p = scene_frame(gpu, &target, &mut scene, [0.25, 0.25, 0.25, 1.0], |_| {});
        every(&p, "exposure", &|c| (187..=188).contains(&c[0]));

        // PBR Neutral: a mid colour barely moves (0.5 -> 0.46, byte 181)...
        scene.set_tonemapping(gpu, Tonemap::Neutral, 1.0);
        let p = scene_frame(gpu, &target, &mut scene, [0.5, 0.5, 0.5, 1.0], |_| {});
        every(&p, "neutral mid", &|c| (179..=183).contains(&c[0]));
        // ...and a very bright one lands just under white instead of
        // clipping.
        let p = scene_frame(gpu, &target, &mut scene, [4.0, 4.0, 4.0, 1.0], |_| {});
        every(&p, "neutral bright", &|c| (245..=254).contains(&c[0]));
        // ACES: 4.0 is all but white; black stays black.
        scene.set_tonemapping(gpu, Tonemap::Aces, 1.0);
        let p = scene_frame(gpu, &target, &mut scene, [4.0, 0.0, 0.0, 1.0], |_| {});
        every(&p, "aces", &|c| c[0] >= 250 && c[1] == 0);

        // A new size: new textures, the same picture.
        let small = Offscreen::new(gpu, 4, 4);
        scene.set_tonemapping(gpu, Tonemap::Clamp, 1.0);
        let p = scene_frame(gpu, &small, &mut scene, [1.0, 0.0, 1.0, 1.0], |_| {});
        assert_eq!(scene.size(), (4, 4));
        assert!(p.chunks(4).all(|c| c == [255, 0, 255, 255]));
    }
}

/// The Phase 5 renderers work in the scene pass (depth buffer, 1 or 4
/// samples), and refuse a pass of the other kind.
fn lines_draw_into_the_scene_with_and_without_msaa(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let proj = Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1);
    let view = Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
    let vp = proj * view;
    let mut lines = Lines3d::new();
    lines.line(
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        3.0,
        Color::WHITE,
    );
    for msaa in [false, true] {
        let mut scene = SceneTargets::new(gpu, target.format(), msaa);
        scene.set_tonemapping(gpu, Tonemap::Clamp, 1.0);
        let mut r = LineRenderer::new(gpu, scene.format(), 4);
        let p = scene_frame(gpu, &target, &mut scene, BLACK, |pass| {
            r.draw(pass, &lines, &vp);
        });
        assert_eq!(px(&p, 64, 32, 32), WHITE_PX, "the middle (msaa {msaa})");
        assert_eq!(px(&p, 64, 32, 26), BLACK_PX, "above the line");
        assert_eq!(px(&p, 64, 45, 32), BLACK_PX, "past its end");

        // A renderer made for the screen can't draw into the scene pass.
        let mut screen_lines = LineRenderer::new(gpu, target.format(), 4);
        let wrong = catch_unwind(AssertUnwindSafe(|| {
            scene_frame(gpu, &target, &mut scene, BLACK, |pass| {
                screen_lines.draw(pass, &lines, &vp);
            })
        }));
        assert!(wrong.is_err(), "the wrong kind of target must be refused");
    }
}

/// A camera at (0, 0, 5) looking at the origin, 90° tall, square.
fn mesh_camera() -> Mat4 {
    let proj = Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1);
    proj * Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y)
}

/// Light straight down the camera's view, no ambient: a face turned to
/// the camera shows exactly its tint.
fn head_on() -> Light {
    Light {
        direction: -Vec3::Z,
        sun: LinearRgba::WHITE,
        ambient: LinearRgba::BLACK,
    }
}

/// A mesh renderer with the stores it draws materials from: no
/// materials and no textures unless a test adds some.
struct Rig {
    renderer: MeshRenderer,
    materials: Materials,
    textures: Textures,
    /// Where the frames fall between ticks (D112): the latest tick,
    /// unblended, unless a test says otherwise.
    blend: Blend,
}

impl std::ops::Deref for Rig {
    type Target = MeshRenderer;
    fn deref(&self) -> &MeshRenderer {
        &self.renderer
    }
}

impl std::ops::DerefMut for Rig {
    fn deref_mut(&mut self) -> &mut MeshRenderer {
        &mut self.renderer
    }
}

/// A scene and a mesh renderer for a 64 x 64 target, with the clamp
/// tonemap so colours come out as drawn.
fn mesh_setup(gpu: &Gpu, target: &Offscreen, msaa: bool) -> (SceneTargets, Rig) {
    let mut scene = SceneTargets::new(gpu, target.format(), msaa);
    scene.set_tonemapping(gpu, Tonemap::Clamp, 1.0);
    let mut renderer = MeshRenderer::new(gpu, scene.format());
    renderer.set_light(head_on());
    let rig = Rig {
        renderer,
        materials: Materials::new(),
        textures: Textures::new(gpu),
        blend: Blend::default(),
    };
    (scene, rig)
}

/// One frame of meshes, as a game draws it (D81): prepare, the scene
/// pass, the tonemap. Returns the pixels and what the GPU says it drew.
fn mesh_frame(
    gpu: &Gpu,
    target: &Offscreen,
    scene: &mut SceneTargets,
    meshes: &mut Rig,
    store: &Meshes,
    instances: &mut Instances,
    view_proj: &Mat4,
) -> (Vec<u8>, MeshStats) {
    let (w, h) = target.size();
    scene.resize(gpu, w, h);
    let mut f = FrameEncoder::new(gpu, None);
    f.set_blend(meshes.blend);
    let Rig {
        renderer,
        materials,
        textures,
        ..
    } = meshes;
    renderer.prepare(&mut f, store, materials, textures, instances, view_proj);
    {
        let mut pass = f.pass(scene.target(), Some(LinearRgba::BLACK), "scene");
        meshes.draw(&mut pass);
    }
    {
        let mut pass = f.pass(target.target(), None, "tonemap");
        scene.tonemap(&mut pass);
    }
    f.submit();
    let stats = meshes.read_stats(gpu, instances);
    let mut pixels = Vec::new();
    target.read_pixels(gpu, &mut pixels);
    (pixels, stats)
}

const RED_PX: [u8; 4] = [255, 0, 0, 255];

/// D74-D78 together: a lit cube, and the depth buffer (not the order of
/// drawing) deciding what is in front.
fn a_lit_cube_hides_what_is_behind_it(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    for msaa in [false, true] {
        let (mut scene, mut meshes) = mesh_setup(gpu, &target, msaa);
        let mut store = Meshes::new();
        let cube = store.add(MeshData::cube());
        let mut instances = Instances::new();
        // The near one first: drawn in this order without a depth buffer,
        // the far one would cover it.
        // Near: 2 wide, its front face 4 away: the middle quarter (24..40).
        instances.add(cube, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0)));
        // Far: 6 wide, its front face 6 away: the middle half (16..48).
        instances.add(
            cube,
            Instance::new(Vec3::new(0.0, 0.0, -4.0))
                .with_scale(Vec3::splat(6.0))
                .with_tint(Color::RED),
        );
        let vp = mesh_camera();
        let (p, stats) = mesh_frame(
            gpu,
            &target,
            &mut scene,
            &mut meshes,
            &store,
            &mut instances,
            &vp,
        );
        let at = |x, y| px(&p, 64, x, y);
        assert_eq!(at(32, 32), WHITE_PX, "the near cube (msaa {msaa})");
        assert_eq!(at(26, 38), WHITE_PX, "inside its edge");
        assert_eq!(at(20, 32), RED_PX, "the far cube around it");
        assert_eq!(at(32, 44), RED_PX);
        assert_eq!(at(8, 32), BLACK_PX, "beside both");
        assert_eq!(at(32, 56), BLACK_PX);
        assert_eq!(
            stats,
            MeshStats {
                instances: 2,
                visible: 2,
                triangles: 24,
                batches: 1
            }
        );
        // An edge pixel is blended with MSAA, hard without.
        let edge = at(23, 32);
        if !msaa {
            assert!(edge == RED_PX || edge == WHITE_PX, "{edge:?}");
        }

        // Light from the side: the faces towards the camera go dark
        // (Lambert), the ambient light is all that is left.
        meshes.set_light(Light {
            direction: -Vec3::X,
            sun: LinearRgba::WHITE,
            ambient: LinearRgba::rgb(0.5, 0.5, 0.5),
        });
        let (p, _) = mesh_frame(
            gpu,
            &target,
            &mut scene,
            &mut meshes,
            &store,
            &mut instances,
            &vp,
        );
        let c = px(&p, 64, 32, 32);
        assert!(
            (187..=188).contains(&c[0]) && c[0] == c[1],
            "ambient only: {c:?}"
        );
    }
}

/// D74, D83, D84: the GPU's copy follows the store: sets, removals, runs,
/// a second store, and a new renderer given the old store.
fn instances_follow_their_store(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
    let mut store = Meshes::new();
    let cube = store.add(MeshData::cube());
    let vp = mesh_camera();
    let mut instances = Instances::new();

    // Nothing to draw is fine.
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert!(p.chunks(4).all(|c| c == BLACK_PX));
    assert_eq!(stats, MeshStats::default());

    let a = instances.add(cube, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0)));
    let mut frame = |meshes: &mut Rig, instances: &mut Instances| {
        let (p, stats) = mesh_frame(gpu, &target, &mut scene, meshes, &store, instances, &vp);
        (px(&p, 64, 32, 32), px(&p, 64, 52, 32), stats.visible)
    };
    assert_eq!(frame(&mut meshes, &mut instances), (WHITE_PX, BLACK_PX, 1));
    // Unchanged: still there (nothing is re-sent, and nothing is lost).
    assert_eq!(frame(&mut meshes, &mut instances), (WHITE_PX, BLACK_PX, 1));
    // Moved to the right and recoloured.
    instances.set(
        a,
        Instance::new(Vec3::new(2.5, 0.0, 0.0))
            .with_scale(Vec3::splat(2.0))
            .with_tint(Color::RED),
    );
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, RED_PX, 1));
    // Behind the camera: culled, not drawn.
    instances.set(a, Instance::new(Vec3::new(0.0, 0.0, 9.0)));
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, BLACK_PX, 0));
    // Hidden by scale 0, even in view.
    instances.set(a, Instance::new(Vec3::ZERO).with_scale(Vec3::ZERO));
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, BLACK_PX, 0));
    instances.set(a, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0)));
    assert_eq!(frame(&mut meshes, &mut instances), (WHITE_PX, BLACK_PX, 1));
    // Removed.
    instances.remove(a);
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, BLACK_PX, 0));

    // A run of 3,000 (the buffers grow), hidden until written.
    let run = instances.add_run(cube, 3000);
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, BLACK_PX, 0));
    for (i, slot) in instances.run_mut(run).iter_mut().enumerate() {
        // All far off to the left, but the last: in the middle.
        #[allow(clippy::cast_precision_loss, reason = "small")]
        let far = Vec3::new(-1000.0 - i as f32, 0.0, 0.0);
        *slot = if i == 2999 {
            Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0))
        } else {
            Instance::new(far)
        };
    }
    assert_eq!(frame(&mut meshes, &mut instances), (WHITE_PX, BLACK_PX, 1));
    // One of the run, changed alone: only its block is sent.
    let h = instances.handle_in_run(run, 2999).unwrap();
    instances.set(
        h,
        Instance::new(Vec3::new(2.5, 0.0, 0.0)).with_scale(Vec3::splat(2.0)),
    );
    assert_eq!(frame(&mut meshes, &mut instances), (BLACK_PX, WHITE_PX, 1));
    // A slot freed and reused by another instance.
    let b = instances.add(cube, Instance::new(Vec3::ZERO).with_tint(Color::RED));
    assert_eq!(b.index(), a.index());
    assert_eq!(frame(&mut meshes, &mut instances), (RED_PX, WHITE_PX, 2));

    // D83, D90: a new renderer (as after a lost GPU), the same stores and
    // handles: the same picture, with nothing marked as changed.
    let (_, mut again) = mesh_setup(gpu, &target, false);
    assert_eq!(frame(&mut again, &mut instances), (RED_PX, WHITE_PX, 2));
    // And another store given to a renderer replaces the first.
    let mut other = Instances::new();
    other.add(
        cube,
        Instance::new(Vec3::new(2.5, 0.0, 0.0))
            .with_scale(Vec3::splat(2.0))
            .with_tint(Color::RED),
    );
    assert_eq!(frame(&mut again, &mut other), (BLACK_PX, RED_PX, 1));
    assert_eq!(frame(&mut again, &mut instances), (RED_PX, WHITE_PX, 2));

    // Everything gone.
    instances.clear();
    assert_eq!(frame(&mut again, &mut instances), (BLACK_PX, BLACK_PX, 0));
}

/// D76: meshes share buffers; adding, replacing and removing them works
/// while instances exist, and a mesh too big for 16-bit indices draws
/// beside the small ones.
/// D112: each frame draws instances between their last two ticks; a new
/// or snapped instance appears where it is; a tick with no change leaves
/// things still.
fn instances_blend_between_ticks(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
    let mut store = Meshes::new();
    let cube = store.add(MeshData::cube());
    let vp = mesh_camera();
    let mut instances = Instances::new();
    let at = |x: f32| Instance::new(Vec3::new(x, 0.0, 0.0)).with_scale(Vec3::splat(2.0));
    // Left (x = -2.5), middle, right (x = 2.5), as pixel columns.
    let mut frame = |meshes: &mut Rig, instances: &mut Instances, tick: u64, alpha: f32| {
        meshes.blend = Blend { alpha, tick };
        let (p, _) = mesh_frame(gpu, &target, &mut scene, meshes, &store, instances, &vp);
        [16, 32, 48].map(|x| px(&p, 64, x, 32) == WHITE_PX)
    };

    // Tick 1: a new instance on the left: snapped, so there at any alpha.
    let a = instances.add(cube, at(-2.5));
    assert_eq!(
        frame(&mut meshes, &mut instances, 1, 0.0),
        [true, false, false]
    );
    // Tick 2: moved right. Halfway through the frame's tick: the middle.
    instances.set(a, at(2.5));
    assert_eq!(
        frame(&mut meshes, &mut instances, 2, 0.5),
        [false, true, false]
    );
    // Later frames of the same tick slide on, nothing re-sent.
    assert_eq!(
        frame(&mut meshes, &mut instances, 2, 1.0),
        [false, false, true]
    );
    assert_eq!(
        frame(&mut meshes, &mut instances, 2, 0.0),
        [true, false, false]
    );
    // Tick 3, nothing changed: it stays on the right.
    assert_eq!(
        frame(&mut meshes, &mut instances, 3, 0.0),
        [false, false, true]
    );
    assert_eq!(
        frame(&mut meshes, &mut instances, 3, 0.5),
        [false, false, true]
    );
    // Tick 4: teleported back left and snapped: no slide.
    instances.set(a, at(-2.5));
    assert!(instances.snap(a));
    assert_eq!(
        frame(&mut meshes, &mut instances, 4, 0.5),
        [true, false, false]
    );
    // Tick 5: moved right without a snap: it slides again.
    instances.set(a, at(2.5));
    assert_eq!(
        frame(&mut meshes, &mut instances, 5, 0.5),
        [false, true, false]
    );

    // A run written each tick, snapped whole once.
    instances.remove(a);
    let run = instances.add_run(cube, 300);
    let place = |instances: &mut Instances, x: f32| {
        let slots = instances.run_mut(run);
        slots.fill(Instance::new(Vec3::new(-1000.0, 0.0, 0.0)));
        slots[299] = at(x);
    };
    place(&mut instances, -2.5);
    assert_eq!(
        frame(&mut meshes, &mut instances, 6, 0.5),
        [true, false, false]
    );
    place(&mut instances, 2.5);
    assert_eq!(
        frame(&mut meshes, &mut instances, 7, 0.5),
        [false, true, false]
    );
    place(&mut instances, -2.5);
    instances.snap_run(run);
    assert_eq!(
        frame(&mut meshes, &mut instances, 8, 0.5),
        [true, false, false]
    );

    // A new renderer (after a lost GPU) has nothing to blend from.
    let (_, mut again) = mesh_setup(gpu, &target, false);
    place(&mut instances, 2.5);
    assert_eq!(
        frame(&mut again, &mut instances, 9, 0.5),
        [false, false, true]
    );
}

fn meshes_are_added_replaced_and_removed(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
    let mut store = Meshes::new();
    let vp = mesh_camera();
    let mut instances = Instances::new();
    let cube = store.add(MeshData::cube());
    let sphere = store.add(MeshData::sphere(32, 16));
    // 257 x 257 = 66,049 vertices: over the 16-bit limit.
    let big = MeshData::plane(256);
    assert!(big.vertices.len() > 65_535);
    let plane = store.add(big);
    assert_eq!(store.len(), 3);

    // Left: a cube. Middle: a sphere. Right: the big plane, stood up to
    // face the camera.
    let stand = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
    let left = instances.add(
        cube,
        Instance::new(Vec3::new(-3.0, 0.0, 0.0)).with_scale(Vec3::splat(2.0)),
    );
    instances.add(
        sphere,
        Instance::new(Vec3::ZERO)
            .with_scale(Vec3::splat(2.0))
            .with_tint(Color::RED),
    );
    instances.add(
        plane,
        Instance::new(Vec3::new(3.0, 0.0, 0.0))
            .with_rotation(stand)
            .with_scale(Vec3::splat(2.0)),
    );
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    let at = |p: &[u8], x, y| px(p, 64, x, y);
    assert_eq!(at(&p, 10, 32), WHITE_PX, "the cube");
    // (Lit head-on in the middle, give or take a pixel's slope.)
    let c = at(&p, 32, 32);
    assert!(c[0] >= 250 && c[1] == 0 && c[2] == 0, "the sphere: {c:?}");
    assert_eq!(at(&p, 52, 32), WHITE_PX, "the big plane");
    // A sphere is round: its corner of the square is empty, and its rim
    // is darker than its middle.
    assert_eq!(at(&p, 25, 25), BLACK_PX);
    let rim = at(&p, 32, 27);
    assert!(rim[0] > 60 && rim[0] < 250 && rim[1] == 0, "{rim:?}");
    assert_eq!(stats.batches, 3);
    assert_eq!(stats.visible, 3);
    assert_eq!(stats.triangles, 12 + 960 + 2 * 256 * 256);

    // The cube's instances become spheres: the handle is kept.
    assert!(store.replace(cube, MeshData::sphere(16, 8)));
    let (p, _) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    // (A sphere seen off to the side isn't lit quite head-on.)
    let c = at(&p, 10, 32);
    assert!(c[0] >= 240 && c[0] == c[1] && c[1] == c[2], "{c:?}");
    assert_eq!(at(&p, 4, 25), BLACK_PX, "the cube's corner is gone");
    // Back to a cube.
    assert!(store.replace(cube, MeshData::cube()));
    let (p, _) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(at(&p, 5, 26), WHITE_PX, "a corner again");

    // A removed mesh draws nothing, though its instance is still there...
    assert!(store.remove(sphere).is_some());
    assert!(store.remove(sphere).is_none() && !store.replace(sphere, MeshData::cube()));
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(at(&p, 32, 32), BLACK_PX);
    assert_eq!((stats.batches, stats.visible), (2, 2));
    // ...and a new mesh in its slot doesn't show for the old instance.
    let newcomer = store.add(MeshData::cube());
    assert_eq!(newcomer.index(), sphere.index());
    assert_ne!(newcomer, sphere);
    let (p, _) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(
        at(&p, 32, 32),
        BLACK_PX,
        "a stale mesh handle shows nothing"
    );
    assert_eq!(at(&p, 10, 32), WHITE_PX);
    assert_eq!(at(&p, 52, 32), WHITE_PX);

    // The newcomer gets an instance of its own, above the middle: only it
    // shows, not the old sphere instance (as a cube).
    let mine = instances.add(newcomer, Instance::new(Vec3::new(0.0, 2.5, 0.0)));
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(at(&p, 32, 14), WHITE_PX, "the newcomer's own instance");
    assert_eq!(at(&p, 32, 32), BLACK_PX, "the old instance stays hidden");
    assert_eq!((stats.batches, stats.visible), (3, 3));
    // An instance added with the stale handle hides nothing of the
    // newcomer's.
    let stale = instances.add(sphere, Instance::new(Vec3::new(0.0, -2.5, 0.0)));
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(at(&p, 32, 14), WHITE_PX);
    assert_eq!(at(&p, 32, 50), BLACK_PX, "the stale one draws nothing");
    assert_eq!(stats.visible, 3);
    instances.remove(mine);
    instances.remove(stale);
    // An instance moved to another mesh.
    instances.set_mesh(left, plane);
    instances.set(
        left,
        Instance::new(Vec3::new(-3.0, 0.0, 0.0))
            .with_rotation(stand)
            .with_scale(Vec3::splat(2.0))
            .with_tint(Color::RED),
    );
    let (p, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut meshes,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(at(&p, 10, 32), RED_PX);
    // The plane's batch, and the newcomer's: the old sphere instance
    // still names its slot, so it keeps a batch that draws nothing.
    assert_eq!(stats.batches, 2);
    assert_eq!(stats.visible, 2, "both planes, nothing else");
}

/// D74's promise, as a test: the compute pass keeps exactly the instances
/// `kiln_math::Frustum` would. Spheres within a hair of a plane may round
/// either way on another GPU (D85): those are counted and bounded.
fn the_gpu_culls_what_the_cpu_frustum_would(gpu: &Gpu) {
    const N: usize = 5_000;
    let target = Offscreen::new(gpu, 32, 32);
    let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
    let mut store = Meshes::new();
    let cube_data = MeshData::cube();
    let sphere_data = MeshData::sphere(8, 4);
    let cube = store.add(cube_data.clone());
    let sphere = store.add(sphere_data.clone());
    let radius = [
        cube_data.bounding_sphere().1,
        sphere_data.bounding_sphere().1,
    ];

    let mut r = Rng::new(74);
    let mut instances = Instances::with_capacity(N);
    let mut spheres: Vec<(Vec3, f32)> = Vec::new();
    for i in 0..N {
        let position = Vec3::new(
            r.range_f32(-60.0, 60.0),
            r.range_f32(-10.0, 10.0),
            r.range_f32(-60.0, 60.0),
        );
        let scale = Vec3::new(
            r.range_f32(0.2, 3.0),
            r.range_f32(0.2, 3.0),
            r.range_f32(0.2, 3.0),
        );
        let rotation = Quat::from_rotation_y(r.range_f32(0.0, 6.0));
        let which = i % 2;
        instances.add(
            [cube, sphere][which],
            Instance::new(position)
                .with_rotation(rotation)
                .with_scale(scale),
        );
        spheres.push((position, radius[which] * scale.x.max(scale.y).max(scale.z)));
    }
    // A few removed, a few hidden: neither is ever visible.
    for i in (0..N).step_by(97) {
        let h = instances.add(cube, Instance::default());
        instances.remove(h);
        spheres[i].1 = 0.0;
    }
    for (i, s) in spheres.iter().enumerate() {
        if s.1 == 0.0 {
            // Slots were handed out in order: slot i is instance i.
            let mut hidden = Instance::new(s.0);
            hidden = hidden.with_scale(Vec3::ZERO);
            #[allow(clippy::cast_possible_truncation, reason = "5,000")]
            let h = kiln_render::InstanceHandle::from_bits((1 << 32) | i as u64).unwrap();
            assert!(instances.set(h, hidden));
        }
    }

    let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let cameras = [
        // D74's three: in the field, above it, looking at the sky.
        (Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.3, -0.1, -1.0)),
        (Vec3::new(0.0, 150.0, 150.0), Vec3::new(0.0, -1.0, -1.0)),
        (Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.0, 1.0, -0.05)),
        (Vec3::new(40.0, 0.0, 40.0), Vec3::new(-1.0, 0.0, -1.0)),
    ];
    let mut seen = [0u32; 4];
    for (c, (eye, dir)) in cameras.into_iter().enumerate() {
        let vp = proj * Mat4::look_to_rh(eye, dir, Vec3::Y);
        let frustum = Frustum::from_view_proj(&vp);
        let (mut sure, mut unsure, mut exact) = (0u32, 0u32, 0u32);
        for &(center, radius) in &spheres {
            if radius == 0.0 {
                continue;
            }
            let d = frustum.signed_distance(center) + radius;
            exact += u32::from(d >= 0.0);
            if d.abs() < 1e-3 {
                unsure += 1;
            } else if d > 0.0 {
                sure += 1;
            }
        }
        let (_, stats) = mesh_frame(
            gpu,
            &target,
            &mut scene,
            &mut meshes,
            &store,
            &mut instances,
            &vp,
        );
        assert!(
            (sure..=sure + unsure).contains(&stats.visible),
            "camera {c}: the GPU kept {}, the CPU {sure} (+{unsure} on a plane)",
            stats.visible
        );
        assert!(unsure <= 3, "camera {c}: {unsure} spheres on a plane");
        if unsure == 0 {
            assert_eq!(stats.visible, exact);
        }
        seen[c] = stats.visible;
    }
    // The views differ as D74's did: part, everything, almost nothing.
    #[allow(clippy::cast_possible_truncation, reason = "5,000")]
    let live = spheres.iter().filter(|s| s.1 > 0.0).count() as u32;
    assert!(seen[0] > live / 10 && seen[0] < live / 2, "{seen:?}");
    assert_eq!(seen[1], live, "{seen:?}");
    assert!(seen[2] < live / 20, "{seen:?}");
}

/// D85: one indirect draw per batch (what a GPU without
/// `INDIRECT_FIRST_INSTANCE` gets) gives the same picture and counts as
/// the multi-draw.
fn batch_by_batch_draws_the_same_picture(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let vp = mesh_camera();
    let mut pictures = Vec::new();
    for fallback in [false, true] {
        let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
        let mut store = Meshes::new();
        if fallback {
            meshes.draw_batch_by_batch();
        }
        let shapes = [
            store.add(MeshData::cube()),
            store.add(MeshData::sphere(16, 8)),
            store.add(MeshData::plane(256)),
            store.add(MeshData::sphere(5, 3)),
        ];
        let mut r = Rng::new(85);
        let mut instances = Instances::new();
        for i in 0..400 {
            let position = Vec3::new(
                r.range_f32(-5.0, 5.0),
                r.range_f32(-5.0, 5.0),
                r.range_f32(-8.0, 2.0),
            );
            #[allow(clippy::cast_possible_truncation, reason = "a byte")]
            let tint = Color::rgb((i * 7) as u8, (i * 13) as u8, 200);
            instances.add(
                shapes[i % 4],
                Instance::new(position)
                    .with_rotation(Quat::from_rotation_x(r.range_f32(0.0, 6.0)))
                    .with_scale(Vec3::splat(r.range_f32(0.2, 0.8)))
                    .with_tint(tint),
            );
        }
        let (p, stats) = mesh_frame(
            gpu,
            &target,
            &mut scene,
            &mut meshes,
            &store,
            &mut instances,
            &vp,
        );
        assert_eq!(stats.batches, 4);
        assert!(stats.visible > 100, "{stats:?}");
        pictures.push((p, stats));
    }
    assert_eq!(pictures[0].1, pictures[1].1, "the same counts");
    // Within a batch the order follows the cull's atomic adds, which can
    // differ run to run; the depth buffer makes the picture the same.
    assert!(pictures[0].0 == pictures[1].0, "the pictures differ");
    assert!(pictures[0].0.chunks(4).any(|c| c != BLACK_PX));
}

/// D75: the four per-instance values reach the material.
fn effect_values_change_the_look(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut meshes) = mesh_setup(gpu, &target, false);
    let mut store = Meshes::new();
    let cube = store.add(MeshData::cube());
    let vp = mesh_camera();
    let mut instances = Instances::new();
    let base = Instance::new(Vec3::ZERO)
        .with_scale(Vec3::splat(2.0))
        .with_tint(Color::rgb(0, 255, 0));
    let h = instances.add(cube, base);
    let mut look = |meshes: &mut Rig, instances: &mut Instances| {
        let (p, _) = mesh_frame(gpu, &target, &mut scene, meshes, &store, instances, &vp);
        px(&p, 64, 32, 32)
    };
    assert_eq!(look(&mut meshes, &mut instances), [0, 255, 0, 255]);
    // Fully decayed: dark and drab, but not black.
    let effects = Effects {
        decay: 255,
        ..Effects::default()
    };
    instances.set(h, base.with_effects(effects));
    let c = look(&mut meshes, &mut instances);
    assert!(c[1] > 40 && c[1] < 160 && c[0] > 20 && c[0] < c[1], "{c:?}");
    // A full flash: white.
    let effects = Effects {
        flash: 255,
        ..Effects::default()
    };
    instances.set(h, base.with_effects(effects));
    assert_eq!(look(&mut meshes, &mut instances), WHITE_PX);
    // Glow needs no light.
    meshes.set_light(Light {
        direction: -Vec3::Z,
        sun: LinearRgba::BLACK,
        ambient: LinearRgba::BLACK,
    });
    instances.set(h, base);
    assert_eq!(look(&mut meshes, &mut instances), BLACK_PX);
    let effects = Effects {
        glow: 255,
        ..Effects::default()
    };
    instances.set(h, base.with_effects(effects));
    assert_eq!(look(&mut meshes, &mut instances), [0, 255, 0, 255]);
}

/// R3 (D90): a mesh removed, then a new renderer (as after a lost GPU):
/// every handle still means its mesh, and a mesh added later takes the
/// removed one's slot without showing for old instances. Before, the
/// game re-added its meshes into a fresh renderer and got other handles:
/// the plane's instance vanished, then drew as the newcomer.
fn handles_survive_a_new_renderer_after_a_removal(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 32, 32);
    let vp = mesh_camera();
    let mut store = Meshes::new();
    store.add(MeshData::cube());
    let sphere = store.add(MeshData::sphere(8, 4));
    let plane = store.add(MeshData::plane(1));
    assert!(store.remove(sphere).is_some());
    let mut instances = Instances::new();
    instances.add(plane, Instance::new(Vec3::ZERO));
    let want = |stats: MeshStats| (stats.visible, stats.triangles);

    let (mut scene, mut r1) = mesh_setup(gpu, &target, false);
    let (_, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut r1,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(want(stats), (1, 2), "before");
    drop(r1);

    let (_, mut r2) = mesh_setup(gpu, &target, false);
    let (_, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut r2,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(want(stats), (1, 2), "a new renderer: still the plane");
    let newcomer = store.add(MeshData::sphere(8, 4));
    assert_eq!(newcomer.index(), sphere.index());
    let (_, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut r2,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(
        want(stats),
        (1, 2),
        "a newcomer in the free slot changes nothing"
    );
    instances.add(newcomer, Instance::new(Vec3::ZERO));
    let (_, stats) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut r2,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(want(stats), (2, 2 + 48), "and draws for its own instances");
}

/// R4 (D90): two renderers drawing one store each see every change.
/// Before, the first renderer's `prepare` took the store's change marks:
/// the second missed a mesh change, sized its regions from counts its GPU
/// mesh table didn't match, and the cull wrote past a region (26
/// triangles reported where 16 were drawn).
fn two_renderers_share_one_store(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 32, 32);
    let vp = mesh_camera();
    let mut store = Meshes::new();
    let m = store.add(MeshData::cube());
    let n = store.add(MeshData::plane(1));
    let p = store.add(MeshData::cube());
    let mut instances = Instances::new();
    let filler = instances.add_run(p, 256); // hidden: scale 0
    let h1 = instances.add(m, Instance::new(Vec3::ZERO));
    instances.add(m, Instance::new(Vec3::ZERO));
    instances.add(n, Instance::new(Vec3::ZERO));
    let (mut scene, mut a) = mesh_setup(gpu, &target, false);
    let (_, mut b) = mesh_setup(gpu, &target, false);
    let mut frame = |r: &mut Rig, instances: &mut Instances| {
        let (_, stats) = mesh_frame(gpu, &target, &mut scene, r, &store, instances, &vp);
        (stats.visible, stats.triangles)
    };
    assert_eq!(frame(&mut a, &mut instances), (3, 12 + 12 + 2));
    assert_eq!(frame(&mut b, &mut instances), (3, 12 + 12 + 2));
    instances.set_mesh(h1, n);
    assert_eq!(frame(&mut a, &mut instances), (3, 2 + 12 + 2));
    let first = instances.handle_in_run(filler, 0).unwrap();
    instances.set_mesh(first, n);
    assert_eq!(frame(&mut b, &mut instances), (3, 16), "B saw A's change");
    assert_eq!(frame(&mut a, &mut instances), (3, 16));
    // Alternating every frame, with changes in between.
    for i in 0..6 {
        let to = if i % 2 == 0 { m } else { n };
        instances.set_mesh(h1, to);
        let want = (3, if i % 2 == 0 { 26 } else { 16 });
        assert_eq!(frame(&mut b, &mut instances), want, "B, step {i}");
        assert_eq!(frame(&mut a, &mut instances), want, "A, step {i}");
    }
}

fn frames_on_several_threads_at_once(gpu: &Gpu) {
    std::thread::scope(|s| {
        for t in 0..4u8 {
            s.spawn(move || {
                let target = Offscreen::new(gpu, 8, 8);
                let mut r = CanvasRenderer::new(gpu, target.format(), 4);
                let color = Color::rgb(60 * t, 255 - 60 * t, 7);
                let mut c = Canvas::new();
                for i in 0..40 {
                    c.clear();
                    // Enough primitives that frames on other threads share
                    // belt chunks if they could.
                    for _ in 0..50 + i {
                        c.rect(Vec2::ZERO, Vec2::new(8.0, 8.0), color);
                    }
                    let p = frame(gpu, &target, BLACK, |pass| r.draw(pass, &c));
                    assert_eq!(
                        px(&p, 8, 4, 4),
                        [60 * t, 255 - 60 * t, 7, 255],
                        "thread {t}, frame {i}"
                    );
                }
            });
        }
    });
}

/// D46's recovery, headless: after a loss, dropping every GPU object and
/// the `Gpu`, then making them again, draws exactly as before.
fn a_lost_gpu_is_rebuilt_and_draws_again(_shared: &Gpu) {
    let mut canvas = Canvas::new();
    canvas.rect(Vec2::new(4.0, 4.0), Vec2::new(8.0, 8.0), Color::WHITE);
    let draw = |gpu: &Gpu, renderer: &mut CanvasRenderer, target: &Offscreen| {
        let pixels = frame(gpu, target, BLACK, |pass| renderer.draw(pass, &canvas));
        (px(&pixels, 16, 8, 8), px(&pixels, 16, 1, 1))
    };

    // This test breaks its GPU on purpose, so it opens its own.
    let old = Gpu::headless().expect("a second GPU device");
    let target = Offscreen::new(&old, 16, 16);
    let mut renderer = CanvasRenderer::new(&old, target.format(), 16);
    assert_eq!(draw(&old, &mut renderer, &target), (WHITE_PX, BLACK_PX));
    old.simulate_loss();
    assert!(old.is_lost());
    drop((renderer, target, old));

    let new = Gpu::headless().expect("a GPU again");
    assert!(!new.is_lost());
    let target = Offscreen::new(&new, 16, 16);
    let mut renderer = CanvasRenderer::new(&new, target.format(), 16);
    assert_eq!(draw(&new, &mut renderer, &target), (WHITE_PX, BLACK_PX));
}

/// A baked texture's file, in memory aligned as the loader's is.
fn baked_texture(format: TexelFormat, w: u32, h: u32, levels: &[&[u8]]) -> AlignedBytes {
    let bytes = kiln_format::texture::write(Name::new("test"), 1, 0, format, w, h, levels);
    let mut a = AlignedBytes::new();
    a.resize(bytes.len()).copy_from_slice(&bytes);
    a
}

/// A 4 x 4 texture of one colour (sRGB bytes).
fn solid_texture(rgba: [u8; 4]) -> AlignedBytes {
    baked_texture(TexelFormat::Rgba8Srgb, 4, 4, &[&rgba.repeat(16)])
}

/// What the asset loader does with a texture (D102): prepare on its own
/// thread, then the copies recorded into a frame.
fn upload_texture(
    gpu: &Gpu,
    rig: &mut Rig,
    handle: TextureHandle,
    file: &AlignedBytes,
) -> Result<u64, RenderError> {
    let file = BakedFile::parse(file.as_bytes()).unwrap();
    let texture = kiln_format::texture::Texture::read(&file).unwrap();
    let loader = gpu.texture_loader();
    let pending =
        std::thread::scope(|s| s.spawn(|| loader.prepare("test", &texture)).join()).unwrap()?;
    let mut f = FrameEncoder::new(gpu, None);
    let bytes = rig.textures.upload(&mut f, handle, pending);
    f.submit();
    Ok(bytes.expect("made for this GPU"))
}

/// Texture handles, as the asset store hands them out.
fn texture_handles(n: usize) -> Vec<TextureHandle> {
    let mut pool = kiln_core::Pool::<()>::new();
    (0..n).map(|_| pool.insert(()).cast()).collect()
}

/// D103: a mesh draws with its material's colour and textures; a
/// texture still loading is grey, a failed one the magenta checker
/// (D106), a removed one grey again.
fn materials_colour_and_texture_meshes(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut rig) = mesh_setup(gpu, &target, false);
    let red = rig
        .materials
        .add(Material::color(LinearRgba::rgb(1.0, 0.0, 0.0)));
    let mut store = Meshes::new();
    let cube = store.add_with_material(MeshData::cube(), Some(red));
    assert_eq!(store.material(cube), Some(red));
    let vp = mesh_camera();
    let mut instances = Instances::new();
    instances.add(cube, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0)));
    let mut frame = |rig: &mut Rig, store: &Meshes, instances: &mut Instances| {
        let (p, _) = mesh_frame(gpu, &target, &mut scene, rig, store, instances, &vp);
        p
    };
    let p = frame(&mut rig, &store, &mut instances);
    assert_eq!(px(&p, 64, 32, 32), [255, 0, 0, 255]);

    // Textured with a texture the store hasn't heard of: loading.
    let [tex] = texture_handles(1).try_into().unwrap();
    let textured = Material {
        base_color_texture: Some(tex),
        ..Material::default()
    };
    assert!(rig.materials.set(red, textured));
    if !rig.textures.is_bindless() {
        // OpenGL: colours only (D103's fallback).
        let p = frame(&mut rig, &store, &mut instances);
        assert_eq!(px(&p, 64, 32, 32), WHITE_PX);
        println!("(colours only: no bindless textures) ");
        return;
    }
    let grey = |c: [u8; 4]| c[0] == c[1] && c[1] == c[2] && (185..=190).contains(&c[0]);
    let p = frame(&mut rig, &store, &mut instances);
    assert!(grey(px(&p, 64, 32, 32)), "{:?}", px(&p, 64, 32, 32));
    rig.textures.set_loading(tex);
    let p = frame(&mut rig, &store, &mut instances);
    assert!(grey(px(&p, 64, 32, 32)));

    rig.textures.set_failed(tex);
    let p = frame(&mut rig, &store, &mut instances);
    let face: Vec<[u8; 4]> = (20..44)
        .flat_map(|y| (20..44).map(move |x| (x, y)))
        .map(|(x, y)| px(&p, 64, x, y))
        .collect();
    assert!(face.contains(&[255, 0, 255, 255]), "no magenta");
    assert!(face.contains(&BLACK_PX), "no black");
    assert!(
        face.iter()
            .all(|&c| c == [255, 0, 255, 255] || c == BLACK_PX || c[1] == 0)
    );

    let bytes = upload_texture(gpu, &mut rig, tex, &solid_texture([0, 255, 0, 255])).unwrap();
    assert_eq!(bytes, 4 * 256, "4 rows, each padded to 256 bytes");
    assert!(rig.textures.is_ready(tex));
    assert_eq!((rig.textures.ready(), rig.textures.gpu_bytes()), (1, bytes));
    let p = frame(&mut rig, &store, &mut instances);
    assert_eq!(px(&p, 64, 32, 32), [0, 255, 0, 255]);

    // A tint multiplies the texture; the default material is white.
    assert!(store.set_material(cube, None));
    let p = frame(&mut rig, &store, &mut instances);
    assert_eq!(px(&p, 64, 32, 32), WHITE_PX);
    assert!(store.set_material(cube, Some(red)));

    rig.textures.remove(tex);
    assert_eq!((rig.textures.ready(), rig.textures.gpu_bytes()), (0, 0));
    let p = frame(&mut rig, &store, &mut instances);
    assert!(grey(px(&p, 64, 32, 32)));

    // A removed material: the default.
    rig.materials.remove(red);
    let p = frame(&mut rig, &store, &mut instances);
    assert_eq!(px(&p, 64, 32, 32), WHITE_PX);
}

/// D103: an alpha-tested material drops what is below its cutoff; an
/// opaque one ignores alpha; a two-sided one shows its back, lit as if
/// it faced the viewer.
fn alpha_tested_and_two_sided_materials(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut rig) = mesh_setup(gpu, &target, false);
    let bindless = rig.textures.is_bindless();
    let [clear, solid] = texture_handles(2).try_into().unwrap();
    // Without bindless textures (OpenGL) the base colour's alpha alone.
    let m = if bindless {
        upload_texture(gpu, &mut rig, clear, &solid_texture([255, 255, 255, 0])).unwrap();
        upload_texture(gpu, &mut rig, solid, &solid_texture([255, 255, 255, 255])).unwrap();
        rig.materials.add(Material {
            base_color_texture: Some(clear),
            ..Material::default()
        })
    } else {
        rig.materials
            .add(Material::color(LinearRgba::new(1.0, 1.0, 1.0, 0.0)))
    };
    let mut store = Meshes::new();
    let plane = store.add_with_material(MeshData::plane(1), Some(m));
    let vp = mesh_camera();
    let mut instances = Instances::new();
    let quarter = std::f32::consts::FRAC_PI_2;
    // Turned from facing up to facing the camera.
    let toward = Quat::from_rotation_x(quarter);
    let h = instances.add(
        plane,
        Instance::new(Vec3::ZERO)
            .with_rotation(toward)
            .with_scale(Vec3::splat(4.0)),
    );
    let mut centre = |rig: &mut Rig, instances: &mut Instances| {
        let (p, _) = mesh_frame(gpu, &target, &mut scene, rig, &store, instances, &vp);
        px(&p, 64, 32, 32)
    };
    // Opaque: alpha 0 is still drawn.
    assert_eq!(centre(&mut rig, &mut instances), WHITE_PX);
    let set = |rig: &mut Rig, f: &dyn Fn(&mut Material)| {
        let mut x = *rig.materials.get(m).unwrap();
        f(&mut x);
        rig.materials.set(m, x);
    };
    set(&mut rig, &|x| x.alpha = AlphaMode::Mask);
    assert_eq!(centre(&mut rig, &mut instances), BLACK_PX);
    if bindless {
        set(&mut rig, &|x| x.base_color_texture = Some(solid));
    } else {
        set(&mut rig, &|x| x.base_color = LinearRgba::WHITE);
    }
    assert_eq!(centre(&mut rig, &mut instances), WHITE_PX);
    // The base colour's alpha counts too.
    set(&mut rig, &|x| {
        x.base_color = LinearRgba::new(1.0, 1.0, 1.0, 0.25)
    });
    assert_eq!(centre(&mut rig, &mut instances), BLACK_PX);
    set(&mut rig, &|x| x.alpha_cutoff = 0.2);
    assert_eq!(centre(&mut rig, &mut instances), WHITE_PX);

    // Its back to the camera: culled, unless two-sided.
    let away = Quat::from_rotation_x(-quarter);
    let v = instances.get(h).unwrap().with_rotation(away);
    instances.set(h, v);
    assert_eq!(centre(&mut rig, &mut instances), BLACK_PX);
    set(&mut rig, &|x| x.double_sided = true);
    assert_eq!(centre(&mut rig, &mut instances), WHITE_PX);
    set(&mut rig, &|x| x.alpha = AlphaMode::Opaque);
    assert_eq!(centre(&mut rig, &mut instances), WHITE_PX);
}

/// The bindless array starts with room for 256 and grows (D103): a
/// texture past that still draws, after the pipelines are rebuilt for
/// the new layout.
fn the_texture_array_grows_past_its_start(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut rig) = mesh_setup(gpu, &target, false);
    if !rig.textures.is_bindless() {
        println!("(skipped: no bindless textures) ");
        return;
    }
    let far = texture_handles(300)[299];
    let m = rig.materials.add(Material {
        base_color_texture: Some(far),
        ..Material::default()
    });
    let mut store = Meshes::new();
    let cube = store.add_with_material(MeshData::cube(), Some(m));
    let vp = mesh_camera();
    let mut instances = Instances::new();
    instances.add(cube, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(2.0)));
    let (p, _) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut rig,
        &store,
        &mut instances,
        &vp,
    );
    assert_ne!(px(&p, 64, 32, 32), [0, 0, 255, 255]);
    upload_texture(gpu, &mut rig, far, &solid_texture([0, 0, 255, 255])).unwrap();
    let (p, _) = mesh_frame(
        gpu,
        &target,
        &mut scene,
        &mut rig,
        &store,
        &mut instances,
        &vp,
    );
    assert_eq!(px(&p, 64, 32, 32), [0, 0, 255, 255]);
}

/// BC textures (D103) copy in whole 4 x 4 blocks, even for the 2 x 2 and
/// 1 x 1 levels; every level arrives.
fn block_compressed_textures_upload_every_level(gpu: &Gpu) {
    let target = Offscreen::new(gpu, 64, 64);
    let (mut scene, mut rig) = mesh_setup(gpu, &target, false);
    if !rig.textures.is_bindless() {
        println!("(skipped: no bindless textures) ");
        return;
    }
    // A BC4 block whose first endpoint is 255 and every index 0: all 1.0.
    let block = [255u8, 0, 0, 0, 0, 0, 0, 0];
    let level0 = block.repeat(4);
    let file = baked_texture(TexelFormat::Bc4, 8, 8, &[&level0, &block, &block, &block]);
    let [tex] = texture_handles(1).try_into().unwrap();
    match upload_texture(gpu, &mut rig, tex, &file) {
        Ok(_) => {}
        Err(e) => {
            println!("(skipped: {e}) ");
            return;
        }
    }
    let m = rig.materials.add(Material {
        base_color_texture: Some(tex),
        ..Material::default()
    });
    let mut store = Meshes::new();
    let cube = store.add_with_material(MeshData::cube(), Some(m));
    let vp = mesh_camera();
    // Far away and small, so the smallest levels are sampled too.
    // (0.25 is about 1.6 pixels across: 8 texels to 1.6 pixels samples
    // level 2 or 3.)
    for s in [2.0f32, 0.25] {
        let mut instances = Instances::new();
        instances.add(cube, Instance::new(Vec3::ZERO).with_scale(Vec3::splat(s)));
        let (p, _) = mesh_frame(
            gpu,
            &target,
            &mut scene,
            &mut rig,
            &store,
            &mut instances,
            &vp,
        );
        let around: Vec<[u8; 4]> = (28..36)
            .flat_map(|y| (28..36).map(move |x| (x, y)))
            .map(|(x, y)| px(&p, 64, x, y))
            .collect();
        assert!(around.contains(&[255, 0, 0, 255]), "scale {s}: {around:?}");
        assert!(
            around
                .iter()
                .all(|&c| c == [255, 0, 0, 255] || c == BLACK_PX),
            "scale {s}: {around:?}"
        );
    }
}
