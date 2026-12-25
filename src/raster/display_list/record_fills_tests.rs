use super::super::record_boolean::test_support::solid;
use super::*;
use crate::ir::GradientStop;
use crate::raster::exact::over;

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
fn a_solid_and_a_constant_gradient_over_it_join_if_nothing_else_is_painted() {
    use BlendMode::{Normal, PassThrough};
    let blue = ColorRgba::new(BLUE[0], BLUE[1], BLUE[2], 0.5);
    let red = || tint(RED, 0.5, Normal);
    let pair = [red(), tint(RED, 0.0, Normal), ramp([blue; 2])];
    let layers = fill_layers(&pair, PassThrough);
    let [FillLayer::Constant(cmd)] = &layers[..] else {
        panic!("expected one constant, got {layers:?}");
    };
    // Blue over red, each at half strength.
    assert_eq!(
        cmd.paint,
        ResolvedPaint::Constant([0.25, 0.125, 0.375, 0.75])
    );
    assert_eq!(cmd.opacity, 1.0);

    let solids = |count| vec![("solid", Normal); count];
    assert_eq!(kinds(&[ramp([blue; 2]), red()], PassThrough), solids(2));
    assert_eq!(kinds(&[red(), red()], PassThrough), solids(2));
    let more = [red(), ramp([blue; 2]), red()];
    assert_eq!(kinds(&more, PassThrough), solids(3));
}

/// Cells of Figma's exports whose value depends on what is stored together.
#[test]
fn stacks_of_constant_paints_have_the_colours_of_figma() {
    let hex = |rgba: u32| {
        let [r, g, b, a] = rgba.to_be_bytes().map(|byte| f32::from(byte) / 255.0);
        ColorRgba::new(r, g, b, a)
    };
    let solid = |rgba, opacity| {
        let mut paint = tint(RED, 1.0, BlendMode::Normal);
        paint.kind = PaintKind::Solid {
            color: hex(rgba),
            token_ref: None,
        };
        paint.opacity = opacity;
        paint
    };
    let flat = |rgba| ramp([hex(rgba); 2]);
    let faded = Paint {
        opacity: 0.3,
        ..flat(0xE0A0_40FF)
    };
    for (cell, paints, want) in [
        (
            "st-sg",
            vec![solid(0x3366_99FF, 1.0), flat(0xFF80_0040)],
            [102, 109, 115],
        ),
        (
            "c-st-gop",
            vec![solid(0x2040_60FF, 1.0), faded],
            [90, 93, 86],
        ),
        (
            "st-gg",
            vec![flat(0x3366_99FF), flat(0xFF80_0040)],
            [102, 108, 115],
        ),
        (
            "st-gg-half",
            vec![flat(0x3366_9980), flat(0xFF80_0040)],
            [179, 165, 153],
        ),
        (
            "st-sgs",
            vec![
                solid(0x3366_99FF, 1.0),
                flat(0xFF80_0040),
                solid(0x00FF_00FF, 0.1),
            ],
            [92, 122, 104],
        ),
        (
            "c-st-gsg",
            vec![
                flat(0x2040_60FF),
                solid(0xE0A0_40FF, 0.3),
                flat(0x00FF_0020),
            ],
            [78, 113, 75],
        ),
    ] {
        let layers = fill_layers(&paints, BlendMode::PassThrough);
        let found = layers.into_iter().fold([255; 4], |page, layer| {
            let FillLayer::Constant(cmd) = layer else {
                panic!("{cell} has only constants");
            };
            let color = match cmd.paint {
                ResolvedPaint::Solid(color) => premultiplied(color, cmd.opacity),
                ResolvedPaint::Constant(color) => color,
                other => panic!("{other:?} is no constant"),
            };
            over(color.map(store), page)
        });
        assert_eq!(found[..3], want, "{cell}");
    }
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
