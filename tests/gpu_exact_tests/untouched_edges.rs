use akort_design::ir::{BlendMode, Transform2D};
use akort_design::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, PathId,
};

use super::harness::{Canvas, Gpu, MODES, View, fill, list, rect_path, unit};

const SIZE: [u32; 2] = [48, 40];
/// What the group draws or blurs, and the whole pixels around it.
const CONTENT: [f32; 4] = [18.25, 12.5, 30.0, 25.75];
const CONTENT_PIXELS: [u32; 4] = [18, 12, 30, 26];

/// A slight turn, so that its edges cut every pixel differently.
fn tilted() -> Transform2D {
    let (sin, cos) = 0.21_f32.sin_cos();
    Transform2D {
        m00: cos,
        m01: -sin,
        m02: 6.0,
        m10: sin,
        m11: cos,
        m12: -2.0,
    }
}

fn clip(path: PathId) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: tilted(),
        inverted: false,
    }
}

fn glass(path: PathId) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        radius: 3.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
    }
}

fn pass_through(content: PathId) -> Vec<PaintCmd> {
    vec![
        PaintCmd::PushPassThroughLayer {
            opacity: 0.6,
            layer_blur_radius: None,
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: None,
        },
        fill(content, [204, 26, 77, 204]),
        PaintCmd::PopPassThroughLayer,
    ]
}

/// The layer that writes the blurred backdrop over the whole frame.
fn layer_over_glass(content: PathId) -> Vec<PaintCmd> {
    vec![
        PaintCmd::PushIsolatedLayer {
            opacity: 0.6,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: vec![glass(content)],
            bounds_hint: None,
        },
        fill(content, [204, 26, 77, 204]),
        PaintCmd::PopIsolatedLayer,
    ]
}

fn background_blur(content: PathId) -> Vec<PaintCmd> {
    vec![PaintCmd::BackgroundBlur {
        spec: glass(content),
        opacity: 0.6,
    }]
}

/// Opaque shapes with antialiased edges all over the frame, and `group` over them.
fn scene(clipped: bool, group: impl FnOnce(PathId) -> Vec<PaintCmd>) -> DisplayList {
    let shapes = |b: &mut DisplayListBuilder| {
        for (index, ink) in [[23, 179, 87, 255], [240, 61, 5, 255], [12, 40, 201, 255]]
            .into_iter()
            .enumerate()
        {
            let left = 2.0 + 15.0 * index as f32;
            let path = rect_path(b, [left, 4.0, left + 9.0, 34.0]);
            let mut shape = fill(path, ink);
            if let PaintCmd::FillPath { transform, .. } = &mut shape {
                *transform = tilted();
            }
            b.push_cmd(shape).unwrap();
        }
    };
    list(|b| {
        shapes(b);
        let content = rect_path(b, CONTENT);
        let window = rect_path(b, [8.0, 6.0, 36.0, 20.0]);
        let group = group(content);
        let (open, close) = if clipped {
            (vec![clip(window)], vec![PaintCmd::PopClip])
        } else {
            (Vec::new(), Vec::new())
        };
        for cmd in open.into_iter().chain(group).chain(close) {
            b.push_cmd(cmd).unwrap();
        }
    })
}

#[test]
fn a_group_keeps_the_samples_of_edges_it_does_not_change() {
    let Some(mut gpu) = Gpu::open("a_group_keeps_the_samples_of_edges") else {
        return;
    };
    type Group = fn(PathId) -> Vec<PaintCmd>;
    let groups: [(&str, Group); 3] = [
        ("pass-through group", pass_through),
        ("layer over glass", layer_over_glass),
        ("background blur", background_blur),
    ];
    let [left, top, right, bottom] = CONTENT_PIXELS;
    for (canvas, rounding) in [Canvas::Double, Canvas::Single]
        .into_iter()
        .flat_map(|canvas| MODES.map(|mode| (canvas, mode)))
    {
        let view = View {
            size: SIZE,
            canvas,
            background: Some(unit([255; 4])),
            rounding,
        };
        let without = gpu.premultiplied(&scene(false, |_| Vec::new()), view);
        for (name, group) in groups {
            for clipped in [false, true] {
                let with = gpu.premultiplied(&scene(clipped, group), view);
                let differing: Vec<[u32; 2]> = (0..)
                    .zip(with.iter().zip(&without))
                    .filter(|(_, (with, without))| with != without)
                    .map(|(index, _): (u32, _)| [index % SIZE[0], index / SIZE[0]])
                    .collect();
                let inside =
                    |[x, y]: &[u32; 2]| (left..right).contains(x) && (top..bottom).contains(y);
                let what = format!("{name}, clipped {clipped}, {canvas:?}, {rounding}");
                assert!(differing.iter().any(inside), "{what}: drew nothing");
                let outside: Vec<_> = differing.iter().filter(|at| !inside(at)).collect();
                assert!(outside.is_empty(), "{what}: changed {outside:?}");
            }
        }
    }
}
