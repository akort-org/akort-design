use super::*;
use crate::assets::WorkspaceAssetStore;
use crate::engine::{DesignEngine, resolve_document_view};
use crate::ir::{
    BlendMode, ColorRgba, Effect, EffectKind, InstanceOverride, LayerOverride, LayerVisualOverride,
    ParseMode, RenderBackend, TokenAlpha, VisualField, encode_ref,
};
use crate::lang::AkDesignParser;
use crate::limits::DesignLimits;
use crate::linker::{link_project, load_project_graph};
use crate::raster::svg_export::export_svg_with_budget;
use crate::raster::{RasterOptions, Rasterizer};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const SOURCE: &str = r##"design "D" version=1 {
  tokens "T" modes=[light, dark] {
    color ink = #ff0000 dark=#00ff00
    color soft = #000000
    space pad = 12
  }
  styles { paint brand fill=$ink }
  component "C" id="c" w=20 h=20 {
    rect "R" id="c.r" w=10 h=10 fill=#0000ff
  }
  page "P" id="p" {
    artboard "S" id="s" w=60 h=60 {
      rect "R" id="r" x=5 y=5 w=10 h=10 fill=$ink
      instance id="i" component="c" x=30 y=30 { override "c.r" fill=$ink }
      frame "G" id="g" x=20 y=0 w=10 h=10
    }
  }
}
"##;

fn faded(name: &str, percent: &str) -> String {
    encode_ref(name, TokenAlpha::parse_modifier(percent).expect("alpha"))
}

fn doc() -> AkDesignDocument {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.akd"), SOURCE).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let parser = AkDesignParser::new();
    let mode = ParseMode::LosslessImport;
    let graph = load_project_graph(engine.fs(), &parser, "doc.akd", mode).expect("graph");
    link_project(graph).expect("link").document
}

fn node<'a>(doc: &'a mut AkDesignDocument, id: &str) -> &'a mut NodeRecord {
    doc.nodes.get_mut(&NodeId::new(id)).expect("node")
}

fn shadow(token: Option<String>) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 2.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: token,
    }
}

fn dark() -> ThemeOverlay {
    ThemeOverlay {
        active_modes: BTreeMap::from([("T".to_owned(), "dark".to_owned())]),
        ..ThemeOverlay::default()
    }
}

fn view(doc: &AkDesignDocument, overlay: Option<&ThemeOverlay>) -> DesignResult<ResolvedView> {
    let shaper = CosmicTextShaper::new();
    resolve_document_view(doc, overlay, None, &shaper, &DesignLimits::default())
}

fn pixels(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    id: &str,
    background: Option<ColorRgba>,
) -> Vec<u8> {
    let resolved = view(doc, overlay).expect("view");
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        background,
        ..RasterOptions::default()
    };
    let drawn = Rasterizer::new(doc, &resolved, &no_assets(), &shaper, &icons)
        .render_node(&NodeId::new(id), &opts)
        .expect("render");
    drawn.image.pixels.clone()
}

fn ink(overlay: Option<&ThemeOverlay>, alpha: f32) -> ColorRgba {
    match overlay {
        None => ColorRgba::new(1.0, 0.0, 0.0, alpha),
        Some(_) => ColorRgba::new(0.0, 1.0, 0.0, alpha),
    }
}

fn shadow_color(effect: &Effect) -> ColorRgba {
    let EffectKind::DropShadow { color, .. } = effect.kind else {
        panic!("no shadow: {effect:?}");
    };
    color
}

fn with_page_token(token: &str) -> AkDesignDocument {
    let mut doc = doc();
    doc.pages[0].background_token = Some(token.to_owned());
    doc
}

fn with_page_color(color: ColorRgba) -> AkDesignDocument {
    let mut doc = doc();
    doc.pages[0].background = Some(color);
    doc
}

#[test]
fn a_page_background_follows_the_modes_and_overrides_of_the_view() {
    let bound = with_page_token(&faded("T.ink", "20%"));
    let theme = dark();
    for overlay in [None, Some(&theme)] {
        let literal = with_page_color(ink(overlay, 0.2));
        let found = pixels(&bound, overlay, "p", None);
        assert!(found == pixels(&literal, overlay, "p", None), "{overlay:?}");
        assert!(found != pixels(&doc(), overlay, "p", None), "{overlay:?}");
    }
    let plain = with_page_token("T.ink");
    let literal = with_page_color(ink(None, 1.0));
    assert!(pixels(&plain, None, "p", None) == pixels(&literal, None, "p", None));

    let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
    let overridden = ThemeOverlay {
        token_overrides: BTreeMap::from([("T.ink".to_owned(), VariableValue::Color(blue))]),
        ..ThemeOverlay::default()
    };
    let resolved = view(&bound, Some(&overridden)).expect("view");
    let color =
        crate::variables::resolve::page_background(&bound, &resolved.tokens, &bound.pages[0]);
    assert_eq!(color.expect("colour"), Some(ColorRgba { a: 0.2, ..blue }));

    let asked = Some(blue);
    assert!(pixels(&bound, None, "p", asked) == pixels(&doc(), None, "p", asked));
}

#[test]
fn svg_and_a_blur_over_the_page_see_its_token() {
    let glass = |mut doc: AkDesignDocument| {
        let g = node(&mut doc, "g");
        g.effects = vec![Effect {
            kind: EffectKind::BackgroundBlur { radius: 4.0 },
            ..shadow(None)
        }];
        g.fills = vec![Paint {
            opacity: 0.01,
            kind: PaintKind::Solid {
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                token_ref: None,
            },
            ..Paint::default()
        }];
        doc
    };
    let bound = glass(with_page_token(&faded("T.ink", "50%")));
    let literal = glass(with_page_color(ink(None, 0.5)));
    let resolved = view(&bound, None).expect("view");
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let assets = no_assets();
    let raster = Rasterizer::new(&bound, &resolved, &assets, &shaper, &icons);
    let (list, _) = raster
        .record_node(&NodeId::new("g"), &RasterOptions::default())
        .expect("record");
    let below = list.underlay.expect("underlay");
    assert_eq!(below.background, Some(ink(None, 0.5)));

    let svg = |doc: &AkDesignDocument| {
        let resolved = view(doc, None).expect("view");
        let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
        let budget = RequestMemoryBudget::default();
        let page = NodeId::new("p");
        export_svg_with_budget(
            doc,
            &page,
            &resolved,
            &no_assets(),
            &shaper,
            &icons,
            &budget,
        )
        .expect("svg")
        .svg
    };
    assert_eq!(svg(&bound), svg(&literal));
}

#[test]
fn a_page_background_that_is_unknown_or_no_colour_is_an_error() {
    for (token, expected) in [
        ("T.nope{20%}", "unknown variable `$T.nope/20%`"),
        ("T.pad", "`T.pad` must resolve to Color, got Float"),
        (
            "T.pad{20%}",
            "`$T.pad/20%` must resolve to Color, got Float",
        ),
        ("T.ink{20}", "unknown variable `T.ink{20}`"),
    ] {
        let error = view(&with_page_token(token), None).expect_err(token);
        let error = error.to_string();
        assert!(error.contains(expected), "{token}: {error}");
    }
    // A variable that an imported file lacks leaves the stored colour, and the view says so.
    let mut absent = with_page_token("9:9{20%}");
    absent.pages[0].background = Some(ink(None, 0.2));
    let resolved = view(&absent, None).expect("view");
    let named = |diag: &&CapabilityDiagnostic| diag.node_id.as_deref() == Some("p");
    let found = resolved.diagnostics.iter().find(named).expect("diagnostic");
    assert_eq!(found.code, "UnresolvedVariableBinding");
    assert!(
        pixels(&absent, None, "p", None)
            == pixels(&with_page_color(ink(None, 0.2)), None, "p", None)
    );
}

#[test]
fn a_shadow_token_is_drawn_as_its_colour() {
    let theme = dark();
    for overlay in [None, Some(&theme)] {
        let mut bound = doc();
        node(&mut bound, "r").effects = vec![shadow(Some(faded("T.ink", "50%")))];
        let mut literal = doc();
        let mut effect = shadow(None);
        *crate::variables::resolve::shadow_color_mut(&mut effect.kind).unwrap() = ink(overlay, 0.5);
        node(&mut literal, "r").effects = vec![effect];
        assert!(pixels(&bound, overlay, "s", None) == pixels(&literal, overlay, "s", None));
        assert!(pixels(&bound, overlay, "s", None) != pixels(&doc(), overlay, "s", None));
    }
}

fn effects_override(token: &str) -> InstanceOverride {
    let fields = vec![VisualField::Effects(Box::new([shadow(Some(
        token.to_owned(),
    ))]))];
    InstanceOverride {
        target_path: "c.r".to_owned(),
        value: OverrideValue::Layer(Box::new(LayerOverride {
            visual: Some(Box::new(LayerVisualOverride::new(fields))),
            ..LayerOverride::default()
        })),
    }
}

#[test]
fn the_bake_writes_faded_literals_and_keeps_every_reference() {
    let mut source = with_page_token(&faded("T.ink", "20%"));
    let half = faded("T.ink", "50%");
    let paint = |token: &str| Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::default(),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    };
    node(&mut source, "r").fills = vec![paint(&half)];
    node(&mut source, "r").effects = vec![shadow(Some(half.clone()))];
    let instance = node(&mut source, "i");
    instance.instance_overrides[0].value = OverrideValue::Fills(vec![paint(&half)]);
    instance.instance_overrides.push(effects_override(&half));
    let style = source.styles.get_mut("brand").expect("style");
    style.paints = vec![paint(&half)];
    style.effects = vec![shadow(Some(half.clone()))];

    let theme = dark();
    for overlay in [None, Some(&theme)] {
        let invalidation = compute_invalidation_closure(&source, overlay, None);
        let resolved = view(&source, overlay).expect("view");
        let mut baked = source.clone();
        if let Some(overlay) = overlay {
            crate::engine::load::apply_effective_theme_to_doc(&mut baked, overlay, &resolved);
        }
        let mut baked = Cow::Owned(baked);
        let ctx = BakeContext {
            source: &source,
            resolved: &resolved,
            invalidation: &invalidation,
            overlay,
        };
        bake_document(&mut baked, &ctx, &mut Vec::new()).expect("bake");

        let page = &baked.pages[0];
        assert_eq!(page.background, Some(ink(overlay, 0.2)));
        assert_eq!(page.background_token, source.pages[0].background_token);
        let assert_paint = |paint: &Paint| {
            let expected = PaintKind::Solid {
                color: ink(overlay, 0.5),
                token_ref: Some(half.clone()),
            };
            assert_eq!((&paint.kind, paint.opacity), (&expected, 1.0));
        };
        let assert_effect = |effect: &Effect| {
            assert_eq!(shadow_color(effect), ink(overlay, 0.5));
            assert_eq!(effect.color_token.as_ref(), Some(&half));
        };
        let r = &baked.nodes[&NodeId::new("r")];
        assert_paint(&r.fills[0]);
        assert_effect(&r.effects[0]);
        assert_paint(&baked.styles["brand"].paints[0]);
        assert_effect(&baked.styles["brand"].effects[0]);
        let overrides = &baked.nodes[&NodeId::new("i")].instance_overrides;
        let OverrideValue::Fills(paints) = &overrides[0].value else {
            panic!("{overrides:?}");
        };
        assert_paint(&paints[0]);
        let OverrideValue::Layer(layer) = &overrides[1].value else {
            panic!("{overrides:?}");
        };
        let visual = layer.visual.as_ref().expect("visual");
        assert_effect(&visual.effects().expect("effects")[0]);
    }
}

#[test]
fn a_changed_token_reaches_shadows_aliases_and_faded_references() {
    let mut doc = doc();
    let col = doc.collections.get_mut("T").expect("collection");
    let alias = VariableValue::Alias {
        collection: "T".to_owned(),
        name: faded("ink", "50%"),
    };
    let soft = col.variables.get_mut("soft").expect("soft");
    soft.values_by_mode = BTreeMap::from([("light".to_owned(), alias)]);

    let mut variables = BTreeSet::from(["T.ink".to_owned()]);
    propagate_variable_aliases(&doc, &mut variables);
    assert!(variables.contains("T.soft"), "{variables:?}");

    let none = BTreeSet::new();
    let ctx = TokenInvalidationCtx {
        doc: &doc,
        invalidated_collections: &none,
        whole_collection_invalidated: &none,
        invalidated_variables: &variables,
    };
    let is_hit = |node: &NodeRecord| node_references_invalidated_resource(node, &ctx, &none);
    let mut style = doc.styles["brand"].clone();
    style.paints.clear();
    for (token, expected) in [
        (faded("T.ink", "20%"), true),
        ("T.soft".to_owned(), true),
        (faded("T.pad", "20%"), false),
    ] {
        let shadowed = NodeRecord {
            effects: vec![shadow(Some(token.clone()))],
            ..NodeRecord::default()
        };
        assert_eq!(is_hit(&shadowed), expected, "shadow {token}");
        let overridden = NodeRecord {
            instance_overrides: vec![effects_override(&token)],
            ..NodeRecord::default()
        };
        assert_eq!(is_hit(&overridden), expected, "override {token}");
        style.effects = vec![shadow(Some(token.clone()))];
        let found = style_references_invalidated_token(&style, &ctx);
        assert_eq!(found, expected, "style {token}");
    }
}

#[test]
fn an_import_with_a_bound_page_is_baked_and_no_clean_round_trip() {
    let bytes = crate::kiwi::compile_fig(&doc(), &Default::default(), None).expect("compile");
    let (mut doc, _) = crate::kiwi::import_fig(&bytes).expect("import");
    assert!(compute_invalidation_closure(&doc, None, None).is_clean_roundtrip);
    let page = doc
        .pages
        .iter_mut()
        .find(|page| page.name == "P")
        .expect("page");
    page.background_token = Some("T.ink".to_owned());
    assert!(!compute_invalidation_closure(&doc, None, None).is_clean_roundtrip);
}

fn no_assets() -> WorkspaceAssetStore {
    WorkspaceAssetStore::from_asset_store(Default::default())
}

#[test]
fn a_text_paint_agrees_with_its_colour_only_at_the_same_alpha() {
    let doc = doc();
    let half = faded("T.ink", "50%");
    let black = ColorRgba::default();
    for (fill, color, agrees) in [
        (half.clone(), faded("T/ink", "50%"), true),
        (half.clone(), "T.ink".to_owned(), false),
        (half, faded("T.ink", "20%"), false),
        (faded("T.ink", "100%"), "T.ink".to_owned(), true),
    ] {
        let mut text = NodeRecord {
            kind: NodeKind::Text,
            text: Some(Default::default()),
            fills: vec![Paint {
                kind: PaintKind::Solid {
                    color: black,
                    token_ref: Some(fill.clone()),
                },
                ..Paint::default()
            }],
            ..NodeRecord::default()
        };
        text.text.as_mut().unwrap().default_style.color_token = Some(color.clone());
        let found = crate::ir::check_text_fill_color_conflict(&doc, &text);
        assert_eq!(found.is_ok(), agrees, "{fill} {color}");
        assert!(found.err().is_none_or(|message| !message.contains('{')));
        let same =
            crate::ir::same_text_color_source(&doc, (black, Some(&fill)), (black, Some(&color)));
        assert_eq!(same, agrees, "{fill} {color}");
    }
}
