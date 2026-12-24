use super::super::record_boolean::test_support::solid;
use super::*;
use crate::ir::GradientStop;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.25, 0.75];

fn tint([r, g, b]: [f32; 3], a: f32, blend_mode: BlendMode) -> Paint {
    Paint {
        blend_mode,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, a),
            token_ref: None,
        },
        ..solid(0.0)
    }
}

fn ramp(colors: [ColorRgba; 2]) -> Paint {
    let stop = |position, color| GradientStop {
        position,
        color,
        token_ref: None,
    };
    let [first, last] = colors;
    Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![stop(0.0, first), stop(1.0, last)],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..solid(0.0)
    }
}

/// Each layer in short: a solid, a constant or a paint of its own, with its blend mode.
fn kinds(paints: &[Paint], node_mode: BlendMode) -> Vec<(&'static str, BlendMode)> {
    fill_layers(paints, node_mode)
        .into_iter()
        .map(|layer| match layer {
            FillLayer::Constant(cmd) => match cmd.paint {
                ResolvedPaint::Solid(_) => ("solid", cmd.blend_mode),
                ResolvedPaint::Constant(_) => ("constant", cmd.blend_mode),
                other => panic!("{other:?} is no constant"),
            },
            FillLayer::Varying(paint) => ("varying", paint.blend_mode),
        })
        .collect()
}

#[test]
fn constant_gradients_join_what_is_flat_below_them_and_solids_stay_apart() {
    use BlendMode::{Normal, PassThrough};
    let half = |rgb| tint(rgb, 0.5, Normal);
    let [red, blue] = [RED, BLUE].map(|[r, g, b]| ColorRgba::new(r, g, b, 0.5));
    let paints = [
        half(RED),
        tint(RED, 0.0, Normal),
        ramp([blue; 2]),
        ramp([red, blue]),
        ramp([blue; 2]),
        half(BLUE),
        half(RED),
    ];
    assert_eq!(
        kinds(&paints, PassThrough),
        [
            ("constant", Normal),
            ("varying", Normal),
            ("solid", Normal),
            ("solid", Normal),
            ("solid", Normal)
        ]
    );
    let [FillLayer::Constant(cmd), ..] = &fill_layers(&paints, PassThrough)[..] else {
        panic!("expected a constant");
    };
    // Blue over red, each at half strength.
    assert_eq!(
        cmd.paint,
        ResolvedPaint::Constant([0.25, 0.125, 0.375, 0.75])
    );
    assert_eq!(cmd.opacity, 1.0);
}

#[test]
fn an_opaque_constant_hides_the_run_below_it() {
    let paints = [
        tint(RED, 0.5, BlendMode::Normal),
        tint(BLUE, 1.0, BlendMode::Normal),
    ];
    let [r, g, b] = BLUE;
    let expected = ResolvedPaintCmd {
        paint: ResolvedPaint::Solid(ColorRgba::new(r, g, b, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    let layers = fill_layers(&paints, BlendMode::PassThrough);
    assert_eq!(layers, [FillLayer::Constant(expected)]);
}

#[test]
fn only_a_pass_through_node_lets_its_lowest_fill_blend() {
    use BlendMode::{Multiply, Normal, PassThrough, Screen};
    let multiply = || tint(RED, 0.5, Multiply);
    let plain = || tint(BLUE, 0.5, Normal);
    let mut shaded = ramp([0.0, 1.0].map(|v| ColorRgba::new(v, v, v, 1.0)));
    shaded.blend_mode = Multiply;
    for (paints, passes, isolated) in [
        (
            vec![multiply()],
            vec![("solid", Multiply)],
            vec![("solid", Normal)],
        ),
        (
            vec![shaded],
            vec![("varying", Multiply)],
            vec![("varying", Normal)],
        ),
        (
            vec![multiply(), plain()],
            vec![("solid", Multiply), ("solid", Normal)],
            vec![("solid", Normal), ("solid", Normal)],
        ),
        (
            vec![multiply(), tint(BLUE, 0.5, Screen)],
            vec![("solid", Multiply), ("solid", Screen)],
            vec![("solid", Normal), ("solid", Screen)],
        ),
        (
            vec![plain(), multiply(), plain()],
            vec![("solid", Normal), ("solid", Multiply), ("solid", Normal)],
            vec![("solid", Normal), ("solid", Multiply), ("solid", Normal)],
        ),
    ] {
        assert_eq!(kinds(&paints, PassThrough), passes);
        for node_mode in [Normal, Screen] {
            assert_eq!(kinds(&paints, node_mode), isolated, "{node_mode:?}");
        }
    }
}
