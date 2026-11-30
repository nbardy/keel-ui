//! Frosted glass (`Draw::BackdropBlur`) on a real GPU. Each expected number is derived in the test's doc comment
//! before the run.
use kit_core::kurbo::{Rect, RoundedRectRadii};
use kit_core::peniko::{Brush, Color};
use kit_core::{Border, Shadow};
use kit_paint::{Draw, DrawList};
use kit_view::testing::text_system;

mod common;
use common::{Harness, Px};

/// RGBA8 bytes of a grey picture, `v(x, y)` per pixel.
fn grey(size: (u32, u32), v: impl Fn(u32, u32) -> u8) -> Vec<u8> {
    (0..size.0 * size.1)
        .flat_map(|i| {
            let v = v(i % size.0, i / size.0);
            [v, v, v, 255]
        })
        .collect()
}

fn list(items: Vec<Draw>) -> DrawList {
    DrawList {
        items,
        ..Default::default()
    }
}
fn glass(rect: Rect, corner: f64, radius: f64) -> Draw {
    Draw::BackdropBlur {
        rect,
        radii: RoundedRectRadii::from_single_radius(corner),
        radius,
    }
}
fn tint(rect: Rect) -> Draw {
    Draw::RoundRect {
        rect,
        radii: RoundedRectRadii::from_single_radius(6.0),
        fill: Brush::Solid(Color::from_rgba8(240, 245, 255, 90)),
        border: Border::Solid {
            width: 1.0,
            color: Color::from_rgba8(255, 255, 255, 60),
        },
        shadow: Shadow::None,
    }
}
fn linear(byte: u8) -> f64 {
    let c = f64::from(byte) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Every kit shader passes naga's validator (the WGSL front end wgpu runs on Metal, Vulkan, DX12 and WebGPU alike),
/// and every uniform is whole 16-byte rows; the blur's per-pass uniform is exactly one row, as `blur.rs` writes it.
#[test]
fn shaders_validate_and_uniforms_are_16_byte_rows() {
    let shaders = [
        ("quad", include_str!("../src/shaders/quad.wgsl")),
        ("tess", include_str!("../src/shaders/tess.wgsl")),
        ("tex", include_str!("../src/shaders/tex.wgsl")),
        ("blur", include_str!("../src/shaders/blur.wgsl")),
    ];
    for (name, src) in shaders {
        let module = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        for (_, var) in module.global_variables.iter() {
            if var.space == naga::AddressSpace::Uniform {
                let size = module.types[var.ty].inner.size(module.to_ctx());
                assert_eq!(size % 16, 0, "{name}: uniform of {size} bytes");
                if name == "blur" {
                    assert_eq!(size, 16, "blur pass uniform");
                }
            }
        }
    }
}

/// Without a backdrop, glass draws nothing: glass + tint is pixel-identical to the tint alone, in one pass. A
/// backdrop with no glass in the frame costs nothing either: still one pass.
#[test]
fn glass_without_a_backdrop_is_the_tinted_rect_alone() {
    let mut text = text_system();
    let card = Rect::new(4.0, 4.0, 28.0, 28.0);
    let clear = Some([0.2, 0.4, 0.6, 1.0]);
    let mut h = Harness::new(32, 32, 1.0);
    h.frame(
        clear,
        &list(vec![glass(card, 6.0, 20.0), tint(card)]),
        &mut text,
    )
    .expect("renders");
    assert_eq!(h.ui.last_stats().passes, 1);
    let with_glass = h.read();
    h.frame(clear, &list(vec![tint(card)]), &mut text)
        .expect("renders");
    assert_eq!(with_glass, h.read());

    h.frame_over(&list(vec![tint(card)]), &mut text)
        .expect("renders");
    assert_eq!(h.ui.last_stats().passes, 1, "no glass, no blur passes");
}

/// Sigma 8 over a checker of period 8 (64 px backdrop): `BlurKey` picks 3 levels (d ≈ 0.62), so 5 blur passes + the
/// UI pass = 6. The Gaussian leaves contrast e^-39, so the interior is the linear-light mean 0.5 = byte 188 on this
/// Unorm target. Outside the rounded rect (the corner cut included) the scene is untouched.
#[test]
fn glass_blurs_the_backdrop_inside_its_rounded_rect_only() {
    let mut text = text_system();
    let mut h = Harness::new(64, 64, 1.0);
    let checker = |x: u32, y: u32| if (x / 4 + y / 4).is_multiple_of(2) { 0 } else { 255 };
    h.seed(&grey(h.size, checker));
    let card = Rect::new(8.0, 8.0, 56.0, 56.0);
    h.frame_over(&list(vec![glass(card, 12.0, 8.0)]), &mut text)
        .expect("renders");
    assert_eq!(h.ui.last_stats().passes, 6);
    let px = h.read();
    let at = |x: u32, y: u32| -> Px { px[(y * 64 + x) as usize] };
    let mut interior = Vec::new();
    for y in 16..48 {
        for x in 16..48 {
            interior.push(at(x, y)[0]);
        }
    }
    let (lo, hi) = (
        interior.iter().min().copied(),
        interior.iter().max().copied(),
    );
    assert!(
        lo >= Some(178) && hi <= Some(198),
        "interior spans {lo:?}..{hi:?}, want 188 ± 10"
    );
    for y in 0..64 {
        for x in 0..64 {
            let outside = !(8..56).contains(&x) || !(8..56).contains(&y);
            if outside {
                let v = checker(x, y);
                assert_eq!(
                    at(x, y),
                    [v, v, v, 255],
                    "({x},{y}) outside the card changed"
                );
            }
        }
    }
    // Pixel (8, 8) is 16.3 px from the 12 px corner arc's centre (20, 20): fully outside the rounded rect.
    for (x, y) in [(8, 8), (55, 8), (8, 55), (55, 55)] {
        let v = checker(x, y);
        assert_eq!(at(x, y), [v, v, v, 255], "corner ({x},{y}) changed");
    }
}

/// The strength model in `blur.rs`: a step edge blurred by a Gaussian of sigma 12 rises from 10% to 90% (linear
/// light) over 2.563 sigma = 30.8 px. Measured on an sRGB target (the other colour path), within 20%.
#[test]
fn blur_strength_matches_the_gaussian_model() {
    let mut text = text_system();
    let mut h = Harness::with_format(256, 64, 1.0, wgpu::TextureFormat::Rgba8UnormSrgb);
    h.seed(&grey(h.size, |x, _| if x < 128 { 0 } else { 255 }));
    let all = Rect::new(0.0, 0.0, 256.0, 64.0);
    h.frame_over(&list(vec![glass(all, 0.0, 12.0)]), &mut text)
        .expect("renders");
    let px = h.read();
    let row: Vec<f64> = (0..256)
        .map(|x| linear(px[(32 * 256 + x) as usize][0]))
        .collect();
    let cross = |level: f64| -> f64 {
        let i = row
            .iter()
            .position(|&v| v >= level)
            .expect("edge reaches level");
        let (a, b) = (row[i - 1], row[i]);
        (i - 1) as f64 + (level - a) / (b - a)
    };
    let width = cross(0.9) - cross(0.1);
    let sigma = width / 2.563;
    assert!(
        (sigma - 12.0).abs() <= 2.4,
        "measured sigma {sigma:.2} (10-90 width {width:.1} px), model 12"
    );
}
