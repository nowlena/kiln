//! Headless GPU tests: draw into an offscreen target, read the pixels back,
//! check them exactly.
//!
//! They need a GPU, but a software one is enough (llvmpipe on Linux, WARP
//! on Windows). On a machine with none at all they print a note and pass,
//! unless `KILN_REQUIRE_GPU=1` is set (CI sets it), when they fail.

use kiln_render::{Gpu, Offscreen, Triangle, TriangleRenderer};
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

/// Renders `triangles` over `clear` into a `w` × `h` target; returns the
/// RGBA bytes.
fn render(gpu: &Gpu, w: u32, h: u32, clear: [f32; 4], triangles: &[Triangle]) -> Vec<u8> {
    let target = Offscreen::new(gpu, w, h);
    let mut r = TriangleRenderer::new(gpu, target.format(), 4);
    r.draw(gpu, target.target(), clear, triangles);
    let mut pixels = Vec::new();
    target.read_pixels(gpu, &mut pixels);
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    pixels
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
    r.draw(gpu, target.target(), BLACK, &[under, over, corner]);
    assert!(r.capacity() >= 3);
    let mut p = Vec::new();
    target.read_pixels(gpu, &mut p);
    assert_eq!(px(&p, 64, 32, 32), [0, 0, 255, 255], "blue over green");
    // `under`'s base is at y = -0.4 (row 44.8), `over`'s at -0.15 (36.8).
    assert_eq!(px(&p, 64, 32, 42), [0, 255, 0, 255], "green around it");
    assert_eq!(px(&p, 64, 6, 6), [0, 0, 255, 255], "the third triangle");

    // A second frame on the same renderer replaces the first.
    r.draw(gpu, target.target(), BLACK, &[]);
    target.read_pixels(gpu, &mut p);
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
