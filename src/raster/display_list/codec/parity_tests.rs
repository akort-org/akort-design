//! Codec tests of the newer Figma looks: glass of any outline, shadows of rings, fading fills, grain and progressive blurs.

use super::tests::{cpu_replay, encode_to_vec};
use super::validate::replay_depth;
use super::{ListDecodeError, decode_list};
use crate::ir::{BlendMode, BooleanOp, ColorRgba, ImageScaleMode, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, FadingFill,
    GlassSpec, NoiseSpec, PackedGradientStop, PaintCmd, PathData, PathFillRule, PathId,
    ProgressiveBlurSpec, ResolvedPaint, TextureSpec,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::exact::noise_field::NoiseKind;

const MIB: usize = 1024 * 1024;
const TURNED: Transform2D = Transform2D {
    m00: 0.8,
    m01: -0.6,
    m02: 9.25,
    m10: 0.6,
    m11: 0.8,
    m12: 1.5,
};
/// Below the step of an `f32` at 100, so a lost anchor could not be found again from the operands.
const ANCHOR: [f32; 2] = [1.000_000_1, -0.0];

fn budget() -> RequestMemoryBudget {
    RequestMemoryBudget::new(16 * MIB)
}

fn builder() -> DisplayListBuilder {
    let background = Some(ColorRgba::new(0.9, 0.7, 0.2, 1.0));
    DisplayListBuilder::new([0.0, 0.0, 32.0, 24.0], background, budget()).unwrap()
}

fn leaf(path: PathId) -> BooleanExpr {
    BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::EvenOdd,
        transform: Transform2D::identity(),
    }
}

fn nested(path: PathId, depth: usize) -> BooleanExpr {
    (1..depth).fold(leaf(path), |inner, _| BooleanExpr::Combine {
        op: BooleanOp::Union,
        children: vec![inner],
    })
}

fn drop_shadow(source: EffectSource) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
        offset: [1.0, 2.0],
        radius: 3.0,
        spread: 1.5,
        show_behind_node: false,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    }
}

fn blur(path: PathId, cut: EffectSource, clip_shadow: Option<[f32; 4]>) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: TURNED,
        radius: 2.0,
        is_rect: false,
        is_in_round_clip: true,
        clip_shadow,
        cut: Some(cut),
        ink: None,
    }
}

fn progressive() -> ProgressiveBlurSpec {
    ProgressiveBlurSpec {
        start_radius: 0.0,
        end_radius: 4.0,
        start: [0.25, 0.0],
        end: [0.75, 1.0],
    }
}

/// Fades by a gradient and by two more paints, one of them an image.
fn fading_paints(b: &mut DisplayListBuilder) -> Vec<(ResolvedPaint, f32)> {
    let stops = [(0.0, 1.0), (1.0, 0.0)].map(|(position, a)| PackedGradientStop {
        position,
        color: ColorRgba::new(1.0, 0.0, 0.0, a),
    });
    let stops = b.push_stops(stops.to_vec()).unwrap();
    let transform = TURNED;
    let image = ResolvedPaint::Image {
        asset_hash: "fading_image".to_owned(),
        node_id: "caster".to_owned(),
        scale_mode: ImageScaleMode::Fit,
        image_transform: None,
        scaling_factor: 1.0,
        turns: QuarterTurns::from_count(1).unwrap(),
        filters: None,
        is_video_poster: false,
        is_direct: false,
    };
    vec![
        (ResolvedPaint::LinearGradient { stops, transform }, 0.8),
        (ResolvedPaint::RadialGradient { stops, transform }, 0.25),
        (image, 1.0),
    ]
}

fn newer_looks() -> DisplayList {
    let mut b = builder();
    let path = b.push_path(PathData::rect([2.0, 2.0, 22.0, 14.0])).unwrap();
    let other = b.push_path(PathData::rect([4.0, 4.0, 18.0, 12.0])).unwrap();
    let paints = fading_paints(&mut b);
    // Not in the order of the paths, as a recorder may ask for them.
    for (path, paints) in [(other, paints.clone()), (path, paints[..2].to_vec())] {
        let fill = FadingFill {
            paints,
            node_size: [20.0, 12.0],
            node_transform: TURNED,
        };
        b.set_fading_fill(path, fill).unwrap();
    }
    let plain = b.push_boolean(leaf(path)).unwrap();
    let own = b.push_boolean_at(nested(path, 3), ANCHOR).unwrap();
    let cast = b.push_boolean_at(nested(other, 2), [-7.5, 3.0]).unwrap();
    assert_eq!(b.boolean(plain), Some(&leaf(path)));
    let ring = EffectSource::SpreadBoolean { own, cast };

    for kind in [
        NoiseKind::Monotone,
        NoiseKind::Duotone,
        NoiseKind::Multitone,
    ] {
        let spec = NoiseSpec {
            kind,
            transform: TURNED,
            node_size: [20.0, 12.0],
            noise_size: [2.0, 3.0],
            density: 0.5,
            color: ColorRgba::new(0.1, 0.2, 0.3, 0.9),
            secondary_color: ColorRgba::new(0.9, 0.8, 0.7, 0.6),
            opacity: 0.75,
            blend_mode: BlendMode::Multiply,
            seed: u32::MAX,
        };
        b.push_cmd(PaintCmd::ApplyNoise { spec }).unwrap();
    }
    b.push_cmd(drop_shadow(ring)).unwrap();
    b.push_cmd(drop_shadow(EffectSource::Path {
        path: other,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
    }))
    .unwrap();
    b.push_cmd(PaintCmd::InnerShadow {
        source: ring,
        color: ColorRgba::new(0.0, 0.0, 0.4, 0.5),
        offset: [0.5, -1.0],
        radius: 2.0,
        spread: -1.0,
        blend_mode: BlendMode::Normal,
    })
    .unwrap();
    for is_rounded_box in [false, true] {
        let spec = GlassSpec {
            path,
            fill_rule: PathFillRule::EvenOdd,
            transform: TURNED,
            params: GlassParams {
                size: [20.0, 12.0],
                corner_radii: [1.0, 2.0, 3.0, 4.0],
                depth: 4.0,
                refraction: 1.2,
                dispersion: 0.1,
                light: 0.5,
                angle_deg: 45.0,
                frost: 2.0,
                bevel: 1.0,
                reflection: 0.3,
            },
            is_rounded_box,
        };
        b.push_cmd(PaintCmd::Glass { spec, opacity: 0.9 }).unwrap();
    }
    let clip_shadow = Some([-3.0, -0.0, 30.5, 20.0]);
    let at = b
        .push_cmd(PaintCmd::BackgroundBlur {
            spec: blur(path, ring, clip_shadow),
            opacity: 0.5,
        })
        .unwrap();
    b.mark_progressive_bg_blur(at, 0, progressive()).unwrap();
    let at = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: vec![blur(path, ring, None), blur(other, ring, clip_shadow)],
            bounds_hint: Some([0.0, 0.0, 32.0, 24.0]),
        })
        .unwrap();
    b.mark_progressive_bg_blur(at, 1, progressive()).unwrap();
    let texture = TextureSpec {
        transform: TURNED,
        node_size: [20.0, 12.0],
        noise_size: [2.0, 2.0],
        radius: 3.0,
        clip_to_shape: true,
        seed: 77,
    };
    b.mark_texture_layer(at, texture).unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id: own,
        transform: Transform2D::identity(),
        node_size: [20.0, 12.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.8, 0.3, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

#[test]
fn newer_looks_round_trip_bit_exact_and_replay_identically() {
    let original = newer_looks();
    let (bytes, images) = encode_to_vec(&original);
    assert!(
        images.contains("fading_image"),
        "an image that only fades a shadow is needed for a replay as well"
    );
    let decoded = decode_list(&bytes, &budget()).expect("decode");
    assert_eq!(decoded.commands, original.commands);
    assert_eq!(decoded.booleans, original.booleans);
    assert_eq!(decoded.fading_fills, original.fading_fills);
    assert_eq!(decoded.texture_layers, original.texture_layers);
    assert_eq!(decoded.progressive_bg_blurs, original.progressive_bg_blurs);
    let bits = |list: &DisplayList, id| {
        let anchor = list.boolean_anchor(BooleanId(id));
        anchor.map(|anchor| anchor.map(f32::to_bits))
    };
    assert_eq!(bits(&decoded, 0), None);
    assert_eq!(bits(&decoded, 1), Some(ANCHOR.map(f32::to_bits)));
    assert!(bits(&decoded, 2).is_some());
    assert_eq!(bits(&decoded, 2), bits(&original, 2));
    assert_eq!(decoded.reserved_bytes(), original.reserved_bytes());

    let (again, images_again) = encode_to_vec(&decoded);
    assert_eq!(bytes, again);
    assert_eq!(images, images_again);
    assert_eq!(cpu_replay(&original, 32, 24), cpu_replay(&decoded, 32, 24));
}

#[test]
fn both_booleans_of_a_ring_count_for_the_replay_depth() {
    for (own_depth, cast_depth) in [(9, 2), (2, 9)] {
        let depth_of = |cmd: fn(PathId, EffectSource) -> PaintCmd| {
            let mut b = builder();
            let path = b.push_path(PathData::rect([0.0, 0.0, 9.0, 9.0])).unwrap();
            let own = b.push_boolean(nested(path, own_depth)).unwrap();
            let cast = b.push_boolean(nested(path, cast_depth)).unwrap();
            let ring = EffectSource::SpreadBoolean { own, cast };
            b.push_cmd(cmd(path, ring)).unwrap();
            let list = b.finish();
            assert_eq!(replay_depth(&list, 8), None);
            replay_depth(&list, 60)
        };
        assert_eq!(depth_of(|_, ring| drop_shadow(ring)), Some(9));
        let cut = depth_of(|path, ring| PaintCmd::BackgroundBlur {
            spec: blur(path, ring, None),
            opacity: 1.0,
        });
        assert_eq!(cut, Some(9));
    }
}

/// Encodes a list that `spoil` made impossible and returns why it is refused.
fn refusal(spoil: impl FnOnce(&mut DisplayList)) -> &'static str {
    let mut list = newer_looks();
    spoil(&mut list);
    let (bytes, _) = encode_to_vec(&list);
    match decode_list(&bytes, &budget()) {
        Err(ListDecodeError::Invalid { what, .. }) => what,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn spoiled_tables_of_newer_looks_are_refused() {
    assert_eq!(
        refusal(|list| list.fading_fills[1].0 = list.fading_fills[0].0),
        "fading_fills not strictly ascending"
    );
    assert_eq!(
        refusal(|list| {
            list.fading_fills[0].1.paints[1].0 = ResolvedPaint::Constant([1.0; 4]);
        }),
        "fading_fill paint must be a gradient or an image"
    );
    assert_eq!(
        refusal(|list| list.boolean_anchors[1].0 = list.boolean_anchors[0].0),
        "boolean_anchors not strictly ascending"
    );
    assert_eq!(
        refusal(|list| list.boolean_anchors[1].0 = BooleanId(9)),
        "BooleanId out of range"
    );
}

#[test]
fn a_ring_of_a_missing_boolean_is_refused() {
    let (bytes, _) = encode_to_vec(&newer_looks());
    // The tag, `own` and `cast`.
    let ring = [4, 1, 0, 0, 0, 2, 0, 0, 0];
    let at = bytes.windows(9).position(|w| w == ring).expect("a ring");
    for id in [at + 1, at + 5] {
        let mut damaged = bytes.clone();
        damaged[id] = 9;
        let found = decode_list(&damaged, &budget());
        assert!(matches!(
            found,
            Err(ListDecodeError::Invalid {
                what: "BooleanId out of range",
                ..
            })
        ));
    }
}
