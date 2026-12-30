use super::super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::*;
use crate::ir::{
    BlendMode, ColorRgba, CornerRadii, Effect, GradientStop, PaintKind, ResolvedView, Stroke,
    StrokeAlign,
};
use crate::raster::display_list::DisplayList;

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn blurred(children: &[&str]) -> NodeRecord {
    let mut root = node("root", NodeKind::Frame, BOX, children);
    root.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 8.0 },
        color_token: None,
    }];
    root
}

fn rect(id: &str, xywh: [f32; 4], opacity: f32) -> NodeRecord {
    let mut n = node(id, NodeKind::Rectangle, xywh, &[]);
    n.fills = vec![solid(0.5)];
    n.fills[0].opacity = opacity;
    n
}

fn record(nodes: Vec<NodeRecord>) -> (DisplayList, BgBlurSpec) {
    let mut list = record_root(nodes, &ResolvedView::default(), "root");
    let found: Vec<_> = (list.commands.iter_mut())
        .flat_map(|command| blurs_of(command).to_vec())
        .collect();
    let [blur] = found[..] else {
        panic!("expected one blur, got {found:?}");
    };
    (list, blur)
}

fn bounds(list: &DisplayList, blur: &BgBlurSpec) -> [f32; 4] {
    list.path(blur.path).unwrap().bounds
}

#[test]
fn a_blur_shows_in_the_outline_of_a_filled_node() {
    let mut root = blurred(&["a"]);
    root.fills = vec![solid(0.01)];
    let (list, blur) = record(vec![root, rect("a", [1.0, 2.0, 10.0, 12.0], 1.0)]);
    assert_eq!(bounds(&list, &blur), [0.0, 0.0, 40.0, 30.0]);
    assert!(blur.is_rect && blur.cut.is_none());
}

#[test]
fn without_a_fill_a_blur_shows_in_the_children_and_reads_only_their_box() {
    let faint = rect("a", [1.0, 2.0, 10.0, 12.0], 0.25);
    let (list, blur) = record(vec![blurred(&["a"]), faint.clone()]);
    assert_eq!(bounds(&list, &blur), [11.0, 22.0, 21.0, 34.0]);
    assert!(blur.is_rect);
    assert!(matches!(blur.cut, Some(EffectSource::Path { .. })));

    let other = rect("b", [21.0, 5.0, 10.0, 20.0], 1.0);
    let (list, blur) = record(vec![blurred(&["a", "b"]), faint, other]);
    assert_eq!(bounds(&list, &blur), [11.0, 22.0, 41.0, 45.0]);
    assert!(!blur.is_rect && blur.cut.is_some());
}

#[test]
fn without_a_fill_a_blur_shows_in_the_stroke() {
    let mut root = blurred(&[]);
    root.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    }];
    let (list, blur) = record(vec![root]);
    assert_eq!(bounds(&list, &blur), [10.0, 20.0, 50.0, 50.0]);
    assert!(!blur.is_rect);
    assert!(matches!(blur.cut, Some(EffectSource::Boolean(_))));
}

#[test]
fn a_blur_shows_nowhere_if_nothing_is_painted() {
    for children in [vec![], vec![rect("a", [1.0, 2.0, 10.0, 12.0], 0.0)]] {
        let mut nodes = vec![blurred(&["a"])];
        nodes.extend(children);
        let (list, blur) = record(nodes);
        assert!(list.path(blur.path).unwrap().is_empty());
    }
}

/// Read from the cells `bb-mode` of `BL3-glass` and `gm-*` of `N4-glass`.
#[test]
fn a_mode_blends_the_blur_and_what_lies_on_it_as_one_layer() {
    let glass = |mode, opacity| {
        let mut root = blurred(&[]);
        root.fills = vec![solid(0.5)];
        (root.blend_mode, root.opacity) = (mode, opacity);
        command_tags(&record(vec![root]).0)
    };
    let one = ["begin", "iso", "bgblur", "fill", "uniso", "end"];
    assert_eq!(glass(BlendMode::Multiply, 1.0), one);
    assert_eq!(glass(BlendMode::Screen, 0.5), one);
    // Such a layer fades over the blurred canvas.
    let faded = ["begin", "iso", "fill", "uniso", "end"];
    assert_eq!(glass(BlendMode::Normal, 0.5), faded);
}

/// Read from the cell `gf-clear` of `N4-glass`, whose gradient ends clear.
#[test]
fn a_glass_with_a_gradient_is_no_plain_rectangle() {
    let stops = [(0.0, 0.6), (1.0, 0.0)].map(|(position, a)| GradientStop {
        position,
        color: ColorRgba::new(1.0, 1.0, 1.0, a),
        token_ref: None,
    });
    let mut gradient = solid(0.5);
    gradient.kind = PaintKind::GradientLinear {
        stops: stops.into(),
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    };
    for (fills, is_rect) in [
        (vec![solid(0.5)], true),
        (vec![gradient.clone()], false),
        (vec![solid(0.5), gradient], false),
    ] {
        let mut root = blurred(&[]);
        root.fills = fills;
        assert_eq!(record(vec![root]).1.is_rect, is_rect);
    }
}

/// Read from the cells `bb-text` of `BL3-glass` and `P2-text-5`, whose letters end 3 and 5 before their box.
#[test]
fn a_text_blurs_its_box_and_sees_what_its_letters_touch() {
    let frame = NodeFrame {
        world_ts: Transform2D {
            m02: 22.0,
            m12: 62.0,
            ..Transform2D::identity()
        },
        abs_origin: (22.0, 62.0),
        w: 140.0,
        h: 60.0,
    };
    let letters = [23.5, 70.0, 135.0, 110.0];
    let of = |kind| blur_boxes(&node("n", kind, BOX, &[]), frame, letters);
    let layout = [22.0, 62.0, 162.0, 122.0];
    assert_eq!(of(NodeKind::Text), (layout, Some(letters)));
    assert_eq!(of(NodeKind::Frame), (letters, None));
    let wide = [20.0, 70.0, 135.0, 110.0];
    let found = blur_boxes(&node("n", NodeKind::Text, BOX, &[]), frame, wide);
    assert_eq!(found, ([20.0, 62.0, 162.0, 122.0], Some(wide)));
}

/// Turned background blurs now use the proven upright-tile L1 lattice and rotated separable tent passes.
#[test]
fn turned_blur_reports_approximation_only_for_non_exact_radius() {
    let reports = |degrees: f32, radius: f32| {
        let mut root = blurred(&["a"]);
        root.fills = vec![solid(0.01)];
        root.rotation = degrees;
        root.effects[0].kind = EffectKind::BackgroundBlur { radius };
        let (list, _) = record(vec![root, rect("a", [0.0, 0.0, 10.0, 10.0], 1.0)]);
        let found = list.diagnostics.iter();
        let found = found.filter(|diag| diag.code == "BlurKernelApproximation");
        found.map(|diag| diag.message.clone()).collect::<Vec<_>>()
    };
    for angle in [0.0, 12.0, 90.0, 180.0] {
        assert_eq!(reports(angle, 6.0), [""; 0], "{angle}");
    }
    assert_eq!(reports(12.0, 3.0).len(), 1);
}

#[test]
fn a_blur_knows_what_the_shadows_of_its_round_clip_paint() {
    let shadow = |offset_y: f32, radius: f32, spread: f32, visible: bool| Effect {
        visible,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            offset_x: 0.0,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node: false,
        },
        color_token: None,
    };
    let found = |effects: Vec<Effect>| {
        let mut root = node("root", NodeKind::Frame, BOX, &["glass"]);
        (root.clips_content, root.corner_radii) = (true, CornerRadii::uniform(8.0));
        root.effects = effects;
        let mut glass = rect("glass", [0.0, 0.0, BOX[2], BOX[3]], 1.0);
        glass.effects = blurred(&[]).effects;
        record(vec![root, glass]).1.clip_shadow
    };
    assert_eq!(found(Vec::new()), None);
    assert_eq!(found(vec![shadow(4.0, 4.0, 0.0, false)]), None);
    let small = shadow(4.0, 4.0, 0.0, true);
    let [x, y, w, h] = BOX;
    let want = [x - 4.0, y, x + w + 4.0, y + h + 8.0];
    assert_eq!(found(vec![small.clone()]), Some(want));
    let both = [x - 28.0, y - 12.0, x + w + 28.0, y + h + 44.0];
    assert_eq!(
        found(vec![small, shadow(16.0, 32.0, -4.0, true)]),
        Some(both)
    );
}

/// Read from the cells `ga-clip-same` and `ga-clip-20` of Figma's `G1-glass-alpha`.
#[test]
fn a_round_clip_counts_for_a_blur_only_if_it_cuts_or_is_filled() {
    let is_in_round_clip = |inset: f32, is_filled: bool, radius: f32| {
        let mut root = node("root", NodeKind::Frame, BOX, &["glass"]);
        (root.clips_content, root.corner_radii) = (true, CornerRadii::uniform(radius));
        if is_filled {
            root.fills = vec![solid(0.5)];
        }
        let size = [BOX[2] - 2.0 * inset, BOX[3] - 2.0 * inset];
        let mut glass = rect("glass", [inset, inset, size[0], size[1]], 1.0);
        glass.effects = blurred(&[]).effects;
        record(vec![root, glass]).1.is_in_round_clip
    };
    assert!(is_in_round_clip(0.0, false, 8.0));
    assert!(!is_in_round_clip(10.0, false, 8.0));
    assert!(is_in_round_clip(10.0, true, 8.0));
    assert!(!is_in_round_clip(0.0, true, 0.0));
}

#[test]
fn glass_effect_records_before_fill_with_decoded_fields() {
    let word = crate::ir::EFFECT_WORDS
        .iter()
        .find(|w| w.word == "glass")
        .unwrap();
    let kind = word.effect(&[
        ("depth", crate::ir::EffectValue::Float(16.0)),
        ("refraction", crate::ir::EffectValue::Float(0.6)),
        ("light", crate::ir::EffectValue::Float(0.4)),
        ("angle", crate::ir::EffectValue::Float(30.0)),
        ("dispersion", crate::ir::EffectValue::Float(0.2)),
        ("frost", crate::ir::EffectValue::Float(4.0)),
    ]);
    let mut root = node("root", NodeKind::Frame, [0.0, 0.0, 80.0, 72.0], &[]);
    root.corner_radii = CornerRadii::uniform(12.0);
    root.fills = vec![solid(0.1)];
    root.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }];
    let list = record_root(vec![root], &ResolvedView::default(), "root");
    assert_eq!(command_tags(&list), ["begin", "glass", "fill", "end"]);
    let PaintCmd::Glass { spec, opacity } = list.commands[1] else {
        panic!("expected Glass command");
    };
    assert_eq!(opacity, 1.0);
    assert_eq!(spec.params.size, [80.0, 72.0]);
    assert_eq!(spec.params.corner_radii, [12.0; 4]);
    assert_eq!(spec.params.depth, 16.0);
    assert_eq!(spec.params.refraction, 0.6);
    assert_eq!(spec.params.light, 0.4);
    assert_eq!(spec.params.angle_deg, 30.0);
    assert_eq!(spec.params.dispersion, 0.2);
    assert_eq!(spec.params.frost, 4.0);
    assert!(
        !list.diagnostics.iter().any(|d| {
            d.code == "GlassFieldDefaulted"
                || (d.code == "GlassEffectApproximated" && d.message.contains("blend mode"))
        }),
        "valid normal glass should not emit field-default or blend-mode diagnostics: {:?}",
        list.diagnostics
    );
}

#[test]
fn asymmetric_corner_radii_evaluate_per_quadrant() {
    use crate::ir::{EFFECT_WORDS, EffectValue};
    use crate::raster::exact::glass::eval_geometry;

    let word = EFFECT_WORDS.iter().find(|w| w.word == "glass").unwrap();
    let kind = word.effect(&[
        ("depth", EffectValue::Float(20.0)),
        ("refraction", EffectValue::Float(0.8)),
        ("light", EffectValue::Float(0.5)),
    ]);
    let mut root = node("root", NodeKind::Frame, [0.0, 0.0, 80.0, 72.0], &[]);
    root.corner_radii = CornerRadii {
        top_left: 4.0,
        top_right: 24.0,
        bottom_right: 0.0,
        bottom_left: 12.0,
    };
    root.fills = vec![solid(0.1)];
    root.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }];
    let list = record_root(vec![root], &ResolvedView::default(), "root");
    let PaintCmd::Glass { spec, .. } = list.commands[1] else {
        panic!("expected Glass command");
    };
    // Near TR (r=24) vs BR (r=0) at symmetric points (74, 6) and (74, 66):
    // TR (r=24) is outside/near corner arc (d=0), BR (r=0) is 6px inside sharp corner (d=6).
    let (disp_tr, d_tr, _) = eval_geometry(74.0, 6.0, &spec.params);
    let (disp_br, d_br, _) = eval_geometry(74.0, 66.0, &spec.params);
    assert!(
        d_tr.abs() < 1e-4 && (d_br - 6.0).abs() < 1e-4,
        "expected TR d=0 (r=24) and BR d=6 (r=0), got d_tr={d_tr}, d_br={d_br}"
    );
    assert!(
        (disp_tr[0] - disp_br[0]).abs() > 5.0,
        "asymmetric corners must refract differently: TR={disp_tr:?} BR={disp_br:?}"
    );
}

#[test]
fn malformed_glass_fields_and_non_normal_effect_blend_mode_emit_diagnostics() {
    use std::collections::BTreeMap;

    use crate::ir::{PropertyValue, UnknownEffectRaw};

    let fields = BTreeMap::from([
        (
            "refractionRadius".to_owned(),
            PropertyValue::String("not-a-number".to_owned()),
        ),
        (
            "refractionIntensity".to_owned(),
            PropertyValue::Float(f64::NAN),
        ),
        ("specularIntensity".to_owned(), PropertyValue::Float(0.4)),
        ("specularAngle".to_owned(), PropertyValue::Float(45.0)),
        ("chromaticAberration".to_owned(), PropertyValue::Float(0.0)),
        ("radius".to_owned(), PropertyValue::Float(2.0)),
    ]);
    let mut root = node("root", NodeKind::Frame, [0.0, 0.0, 80.0, 72.0], &[]);
    root.corner_radii = CornerRadii::uniform(12.0);
    root.fills = vec![solid(0.1)];
    root.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Multiply,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }];
    let list = record_root(vec![root], &ResolvedView::default(), "root");
    let defaulted: Vec<_> = list
        .diagnostics
        .iter()
        .filter(|d| d.code == "GlassFieldDefaulted")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        defaulted.len(),
        2,
        "expected 2 GlassFieldDefaulted diagnostics, got {:?}",
        list.diagnostics
    );
    assert!(
        defaulted.iter().any(|m| m.contains("refractionRadius")),
        "{defaulted:?}"
    );
    assert!(
        defaulted.iter().any(|m| m.contains("refractionIntensity")),
        "{defaulted:?}"
    );
    assert!(
        list.diagnostics
            .iter()
            .any(|d| d.code == "GlassEffectApproximated" && d.message.contains("Multiply")),
        "expected GlassEffectApproximated for non-normal effect blend mode, got {:?}",
        list.diagnostics
    );

    // Also verify the Kiwi binary wire path reports non-finite fields instead of defaulting silently.
    let schema = crate::kiwi::try_default_fig_schema().unwrap();
    let kiwi_effect = crate::kiwi::KiwiValue::Object(BTreeMap::from([
        (
            "type".to_owned(),
            crate::kiwi::KiwiValue::enum_named("GLASS"),
        ),
        (
            "radius".to_owned(),
            crate::kiwi::KiwiValue::Float(f32::INFINITY),
        ),
        (
            "refractionRadius".to_owned(),
            crate::kiwi::KiwiValue::Float(16.0),
        ),
    ]));
    let kiwi_bytes = crate::kiwi::encode_message(schema, "Effect", &kiwi_effect).unwrap();
    let mut kiwi_root = node("kiwi_root", NodeKind::Frame, [0.0, 0.0, 80.0, 72.0], &[]);
    kiwi_root.fills = vec![solid(0.1)];
    kiwi_root.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_kiwi_bytes(kiwi_bytes),
        },
        color_token: None,
    }];
    let kiwi_list = record_root(vec![kiwi_root], &ResolvedView::default(), "kiwi_root");
    assert!(
        kiwi_list
            .diagnostics
            .iter()
            .any(|d| d.code == "GlassFieldDefaulted" && d.message.contains("radius")),
        "expected GlassFieldDefaulted on Kiwi wire path, got {:?}",
        kiwi_list.diagnostics
    );
}

#[test]
fn boolean_glass_resolves_outline_at_drawn_scale_and_reports_empty_outline() {
    use crate::ir::{BooleanOp, EFFECT_WORDS, EffectValue, Transform2D};

    let word = EFFECT_WORDS.iter().find(|w| w.word == "glass").unwrap();
    let glass = Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: word.effect(&[
            ("depth", EffectValue::Float(20.0)),
            ("refraction", EffectValue::Float(0.0)),
            ("light", EffectValue::Float(0.5)),
        ]),
        color_token: None,
    };

    // Union of a 0.00005 x 100 rect scaled by 2,000,000 in X draws a 100x100 square at scene scale.
    let mut leaf = node("leaf", NodeKind::Rectangle, [0.0, 0.0, 0.00005, 100.0], &[]);
    leaf.fills = vec![solid(1.0)];
    let mut scaled_bool = node(
        "scaled_bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 0.00005, 100.0],
        &["leaf"],
    );
    scaled_bool.boolean_op = Some(BooleanOp::Union);
    scaled_bool.transform = Transform2D {
        m00: 2_000_000.0,
        m11: 1.0,
        ..Transform2D::identity()
    };
    scaled_bool.fills = vec![solid(0.1)];
    scaled_bool.effects = vec![glass.clone()];
    let list = record_root(
        vec![scaled_bool, leaf],
        &ResolvedView::default(),
        "scaled_bool",
    );
    let glass_cmd = list.commands.iter().find_map(|c| match c {
        PaintCmd::Glass { spec, .. } => Some(*spec),
        _ => None,
    });
    assert!(
        glass_cmd.is_some(),
        "scaled Boolean that draws 100x100 must keep its Glass command; cmds={:?}, diags={:?}",
        command_tags(&list),
        list.diagnostics
    );
    let spec = glass_cmd.unwrap();
    let path = list.path(spec.path).expect("glass path exists");
    assert!(
        !path.is_empty(),
        "resolved Boolean glass path must be non-empty"
    );

    // A Boolean whose outline genuinely resolves empty (Subtract A - A) must emit a diagnostic, never drop silently.
    let mut a = node("a", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
    a.fills = vec![solid(1.0)];
    let mut b = node("b", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
    b.fills = vec![solid(1.0)];
    let mut empty_bool = node(
        "empty_bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        &["a", "b"],
    );
    empty_bool.boolean_op = Some(BooleanOp::Subtract);
    empty_bool.fills = vec![solid(0.1)];
    empty_bool.effects = vec![glass];
    let empty_list = record_root(
        vec![empty_bool, a, b],
        &ResolvedView::default(),
        "empty_bool",
    );
    assert!(
        empty_list
            .diagnostics
            .iter()
            .any(|d| d.code == "GlassEffectApproximated" && d.message.contains("outline")),
        "expected GlassEffectApproximated diagnostic when Boolean outline resolves empty, got {:?}",
        empty_list.diagnostics
    );
}

#[test]
fn non_rect_glass_drops_diagnostic_for_proven_cases_and_keeps_it_for_bevel_and_reflection() {
    use crate::ir::{EFFECT_WORDS, EffectValue};

    let word = EFFECT_WORDS.iter().find(|w| w.word == "glass").unwrap();
    let make_ellipse = |fields: &[(&'static str, EffectValue)]| {
        let mut el = node("el", NodeKind::Ellipse, [0.0, 0.0, 80.0, 72.0], &[]);
        el.fills = vec![solid(0.01)];
        el.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: word.effect(fields),
            color_token: None,
        }];
        record_root(vec![el], &ResolvedView::default(), "el")
    };

    // Plain ellipse glass (depth, refraction, light, dispersion, frost) is proven by oracle6.
    let plain = make_ellipse(&[
        ("depth", EffectValue::Float(20.0)),
        ("refraction", EffectValue::Float(0.8)),
        ("light", EffectValue::Float(0.5)),
        ("dispersion", EffectValue::Float(1.0)),
        ("frost", EffectValue::Float(8.0)),
    ]);
    assert!(
        !plain
            .diagnostics
            .iter()
            .any(|d| d.code == "GlassEffectApproximated"),
        "proven plain ellipse glass must not emit GlassEffectApproximated: {:?}",
        plain.diagnostics
    );

    // Non-rect bevel (even with light = 0) stays single-point fitted and must emit diagnostic.
    let bevel_only = make_ellipse(&[
        ("depth", EffectValue::Float(20.0)),
        ("refraction", EffectValue::Float(0.8)),
        ("light", EffectValue::Float(0.0)),
        ("bevel", EffectValue::Float(10.0)),
    ]);
    assert!(
        bevel_only
            .diagnostics
            .iter()
            .any(|d| d.code == "GlassEffectApproximated" && d.message.contains("bevel")),
        "non-rect glass with bevel > 0 must emit GlassEffectApproximated: {:?}",
        bevel_only.diagnostics
    );

    // Non-rect reflection stays fitted on one cell and must emit diagnostic.
    let refl = make_ellipse(&[
        ("depth", EffectValue::Float(20.0)),
        ("refraction", EffectValue::Float(0.8)),
        ("light", EffectValue::Float(0.5)),
        ("reflection", EffectValue::Float(20.0)),
    ]);
    assert!(
        refl.diagnostics
            .iter()
            .any(|d| d.code == "GlassEffectApproximated" && d.message.contains("reflection")),
        "non-rect glass with reflection > 0 must emit GlassEffectApproximated: {:?}",
        refl.diagnostics
    );
}
