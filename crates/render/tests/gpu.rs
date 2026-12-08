//! Headless GPU tests: draw into an offscreen target, read the pixels back,
//! check them exactly.
//!
//! They need a GPU, but a software one is enough (llvmpipe on Linux, WARP
//! on Windows). On a machine with none at all they print a note and pass,
//! unless `KILN_REQUIRE_GPU=1` is set (CI sets it), when they fail.

use kiln_math::{Color, LinearRgba, Mat4, Vec2, Vec3};
use kiln_render::{
    Canvas, CanvasRenderer, FrameEncoder, Gpu, GpuTimer, LineRenderer, Lines3d, Offscreen, Pass,
    Triangle, TriangleRenderer,
};
use std::sync::OnceLock;

/// One GPU shared by every test (opening one takes tens of milliseconds).
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| match Gpu::headless() {
        Ok(g) => {
            eprintln!("GPU tests on {}", g.info());
            Some(g)
        }
        Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
            eprintln!("skipping GPU tests: {e}");
            None
        }
        Err(e) => panic!("KILN_REQUIRE_GPU is set, but {e}"),
    })
    .as_ref()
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
fn px(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    pixels[i..i + 4].try_into().unwrap()
}

#[test]
fn clears_every_pixel_to_the_exact_colour() {
    let Some(gpu) = gpu() else { return };
    let pixels = render(gpu, 33, 17, [1.0, 0.0, 1.0, 1.0], &[]);
    assert!(pixels.chunks(4).all(|p| p == [255, 0, 255, 255]));
}

#[test]
fn linear_colours_are_encoded_to_srgb() {
    let Some(gpu) = gpu() else { return };
    // Linear 0.5 is sRGB 0.7354, which is byte 187.5: the GPU may round
    // either way.
    let pixels = render(gpu, 4, 4, [0.5, 0.5, 0.5, 1.0], &[]);
    let p = px(&pixels, 4, 1, 1);
    assert!((187..=188).contains(&p[0]), "{p:?}");
    assert_eq!(p[3], 255);
}

/// A 64 × 64 target is 2 view units tall: 32 pixels per unit, centre at
/// pixel (32, 32), and +y is up (smaller rows).
#[test]
fn a_triangle_lands_where_expected_pointing_up() {
    let Some(gpu) = gpu() else { return };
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

#[test]
fn rotation_turns_counter_clockwise() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn shapes_keep_their_proportions_in_a_wide_target() {
    let Some(gpu) = gpu() else { return };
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

#[test]
fn later_triangles_draw_on_top_and_the_buffer_grows() {
    let Some(gpu) = gpu() else { return };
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

#[test]
fn ten_thousand_triangles_in_one_draw() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn a_rect_covers_exactly_its_pixels() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn text_matches_the_font_bitmap() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn a_one_pixel_line_is_crisp_across_and_soft_at_the_ends() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn draw_order_is_kept_across_rects_lines_and_text() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn alpha_blends_in_linear_space() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn several_draws_and_passes_in_one_frame() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn lines_3d_project_and_clip_at_the_near_plane() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn the_gpu_timer_reports_frame_times() {
    let Some(gpu) = gpu() else { return };
    let mut timer = GpuTimer::new(gpu);
    if !gpu.can_time_gpu() {
        assert!(!timer.enabled());
        return;
    }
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
#[test]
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
#[test]
fn frames_on_several_threads_at_once() {
    let Some(gpu) = gpu() else { return };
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
#[test]
fn a_lost_gpu_is_rebuilt_and_draws_again() {
    if gpu().is_none() {
        return;
    }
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
