//! `angle=` from source text to CPU pixels and SVG.

use akort_design::raster::RasterOutput;
use akort_design::raster::RenderBackend::Cpu;

use crate::angled::*;

const ALONG: &[f32] = &[0.05, 0.3, 0.5, 0.7, 0.95];

fn cpu(size: [u32; 2], paint: &str) -> RasterOutput {
    shoot(&board(size, paint), Cpu, true)
}

fn svg(paint: &str) -> String {
    let (_dir, engine) = engine(&board(WIDE, paint));
    let out = engine
        .export_svg("a.akd", Some("root"), None, None)
        .expect("svg");
    out.svg
}

#[test]
fn angle_180_renders_as_its_transform_for_fills_and_strokes() {
    let [angle, matrix] = LINEAR_180;
    for paint in [fill, stroke] {
        for size in [SQUARE, WIDE] {
            let [angle, bare, matrix] =
                [angle, "angle=180", matrix].map(|turn| cpu(size, &paint("linear", turn)));
            assert_eq!(angle.png_bytes, matrix.png_bytes);
            assert_eq!(bare.png_bytes, matrix.png_bytes);
            let plain = cpu(size, &paint("linear", ""));
            assert_ne!(plain.png_bytes, matrix.png_bytes);
        }
    }
}

#[test]
fn quarter_turns_run_clockwise_from_to_top() {
    for size in [SQUARE, WIDE] {
        for degrees in [0, 90, 180, 270] {
            let out = cpu(size, &fill("linear", &format!("angle={degrees}deg")));
            assert_quarter(degrees, &out.image, ALONG);
        }
    }
}

#[test]
fn diagonal_angles_run_from_corner_to_corner_on_any_box() {
    for size in [SQUARE, WIDE, [32, 96]] {
        for degrees in [45, 135] {
            let out = cpu(size, &fill("linear", &format!("angle={degrees}deg")));
            assert_diagonal(degrees, &out.image);
        }
    }
}

#[test]
fn a_turned_stroke_has_its_dark_and_light_sides() {
    for size in [SQUARE, [96, 64]] {
        for degrees in [0, 90, 180, 270] {
            let image = cpu(size, &stroke("linear", &format!("angle={degrees}deg"))).image;
            // Places in the middle of the four bands of the stroke, never in the unpainted inside.
            let band = [6.0 / size[0] as f32, 6.0 / size[1] as f32];
            let [left, right] = [[band[0], 0.5], [1.0 - band[0], 0.5]].map(|at| grey(&image, at));
            let [top, bottom] = [[0.5, band[1]], [0.5, 1.0 - band[1]]].map(|at| grey(&image, at));
            let (dark, light, one, other) = match degrees {
                0 => (bottom, top, left, right),
                90 => (left, right, top, bottom),
                180 => (top, bottom, left, right),
                _ => (right, left, top, bottom),
            };
            assert!(dark < 50 && light > 205, "{degrees}: {dark} {light}");
            assert!((one - other).abs() <= 3, "{degrees}: {one} {other}");
            assert_eq!(
                grey(&image, [0.5, 0.5]),
                255,
                "the inside stays the white ground"
            );
        }
    }
}

#[test]
fn angular_zero_starts_at_twelve_and_runs_clockwise() {
    for size in [SQUARE, WIDE] {
        let image = cpu(size, &fill("angular", "angle=0deg")).image;
        for (at, wanted) in [
            ([0.55, 0.05], 4),
            ([0.99, 0.5], 64),
            ([0.5, 0.99], 128),
            ([0.01, 0.5], 191),
            ([0.45, 0.05], 251),
        ] {
            let got = grey(&image, at);
            assert!(
                (got - wanted).abs() <= 8,
                "{size:?}: {got} at {at:?}, wanted {wanted}"
            );
        }
    }
}

#[test]
fn diamond_45_is_its_rotation_matrix_and_not_the_plain_diamond() {
    const TURNED: &str =
        "transform=[0.70710677, -0.70710677, 0.5, 0.70710677, 0.70710677, -0.20710678]";
    for paint in [fill, stroke] {
        for size in [SQUARE, WIDE] {
            let [angle, matrix, plain] = ["angle=45deg", TURNED, ""]
                .map(|turn| cpu(size, &paint("diamond", turn)).png_bytes);
            assert_eq!(angle, matrix);
            assert_ne!(angle, plain);
        }
    }
}

#[test]
fn svg_of_the_angle_and_the_transform_are_the_same_string() {
    let [angle, matrix] = LINEAR_180;
    for paint in [fill, stroke] {
        let [angle, matrix, plain] = [angle, matrix, ""].map(|turn| svg(&paint("linear", turn)));
        assert_eq!(angle, matrix);
        assert_ne!(angle, plain);
        assert!(angle.contains("<linearGradient"), "{angle}");
    }
}
