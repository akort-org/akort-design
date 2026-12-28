//! What an export shows of the layers below it in a background blur, whichever way they are loaded, and which it names as left out.
use super::*;
use crate::ir::{CapabilityDiagnostic, NodeId, ParseMode, WireGuid};
use crate::kiwi::convert::{compile_fig, import_fig};
use crate::lang::AkDesignParser;
use crate::linker::{link_project, load_project_graph};

const BLUR: &str = "backdrop-blur 6";

/// A page that holds `layers` from bottom to top, compiled to `doc.fig` in the workspace of the engine.
fn workspace(layers: &str) -> (tempfile::TempDir, DesignEngine, Vec<u8>) {
    let body = format!(
        "design \"D\" version=1 {{\n tokens \"T\" {{\n number none = 0\n }}\n page \"Screens\" id=\"screens\" {{\n{layers}\n }}\n}}\n"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.akdesign"), body).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mode = ParseMode::LosslessImport;
    let graph = load_project_graph(engine.fs(), &AkDesignParser::new(), "doc.akdesign", mode);
    let mut doc = link_project(graph.expect("graph")).expect("link").document;
    // The value Figma stores beside a binding, which the syntax cannot state.
    if let Some(bound) = doc.nodes.get_mut(&NodeId::new("bound")) {
        bound.opacity = 0.0;
    }
    let bytes = compile_fig(&doc, &AssetStore::new(), None).expect("compile");
    std::fs::write(dir.path().join("doc.fig"), &bytes).expect("write");
    (dir, engine, bytes)
}

fn incomplete(diagnostics: &[CapabilityDiagnostic]) -> Vec<CapabilityDiagnostic> {
    let found = diagnostics.iter();
    found
        .filter(|diag| diag.code == "BlurBackdropIncomplete")
        .cloned()
        .collect()
}

/// The PNG of `target` and the ids reported for it, after checking that a scoped import and both full ones agree.
fn exported(layers: &str, target: &str) -> (Vec<u8>, Vec<String>) {
    let (_dir, engine, bytes) = workspace(layers);
    let (req, limits) = (RenderRequest::default(), DesignLimits::default());
    let budget = RequestMemoryBudget::default();
    let render = |doc: &AkDesignDocument, assets| {
        let output = engine.render_doc_to_raster_output_with_limits(
            doc,
            assets,
            None,
            Some(target),
            &req,
            &budget,
            &limits,
        );
        let output = output.expect("render");
        (output.png_bytes, incomplete(&output.diagnostics))
    };
    let import = |scope| {
        import_fig_for_render(FigImportSource::Bytes(&bytes), scope, &budget, &limits)
            .expect("import")
    };
    let targets = [target];
    let (scoped, assets) = import(RenderScope::for_targets(Some(&targets), false, Some(1.0)));
    let found = render(&scoped, assets);
    let (whole, assets) = import(RenderScope::Document);
    assert!(found == render(&whole, assets), "render-only document");
    let (editable, assets) = import_fig(&bytes).expect("import");
    assert!(found == render(&editable, assets), "editable document");

    let direct = engine.render_direct("doc.fig", Some(target), &req);
    let direct = direct.expect("render").output;
    let direct = (direct.png_bytes, incomplete(&direct.diagnostics));
    assert!(
        found == direct,
        "direct render: {:?} {:?}",
        found.1,
        direct.1
    );
    let (png, found) = found;
    let ids = found.into_iter().filter_map(|diag| diag.node_id);
    (png, ids.collect())
}

/// Whether the glass over `layers`, from bottom to top, looks other than alone; nothing may be named.
fn shows(layers: &[&str]) -> bool {
    let glass = glass(BLUR);
    let with = layers.iter().copied().chain([glass.as_str()]);
    let (with, named) = exported(&with.collect::<Vec<_>>().join("\n"), "glass");
    assert!(named.is_empty(), "{layers:?}: {named:?}");
    with != exported(&glass, "glass").0
}

fn rect(id: &str, attributes: &str) -> String {
    format!("  rect \"Layer {id}\" id=\"{id}\" {attributes} fill=#ff0000")
}

fn glass(effect: &str) -> String {
    // Figma draws no glass without a fill.
    let fill = "fill #ffffff opacity=0.01";
    format!("  frame \"Glass\" id=\"glass\" x=100 y=100 w=80 h=60 {{\n {fill}\n {effect}\n }}")
}

#[test]
fn a_page_layer_below_a_blurred_target_is_drawn_for_it_unless_it_blurs_itself() {
    let met = rect("met", "x=60 y=90 w=60 h=60");
    assert!(shows(&[&met]));
    // The export itself is as large as before.
    let size = |layers: &str| {
        let (png, _) = exported(layers, "glass");
        image::load_from_memory(&png).map(|image| (image.width(), image.height()))
    };
    let layers = [met, glass(BLUR)].join("\n");
    assert_eq!(size(&layers).expect("png"), (80, 60));

    let frosted =
        "  frame \"Layer met\" id=\"met\" x=60 y=90 w=60 h=60 fill=#ff0000 {\n backdrop-blur 3\n }";
    let layers = [frosted.to_owned(), glass(BLUR)].join("\n");
    assert_eq!(exported(&layers, "glass").1, ["met"]);

    let (_dir, engine, _) = workspace(&layers);
    let result = engine.render_direct("doc.fig", Some("glass"), &RenderRequest::default());
    let found = incomplete(&result.expect("render").output.diagnostics);
    assert!(
        found[0].message.starts_with("\"Layer met\" lies below"),
        "{}",
        found[0].message
    );
}

#[test]
fn layers_that_cannot_be_behind_the_blur_do_not_show() {
    for attributes in [
        "x=10 y=90 w=60 h=60",
        "x=60 y=90 w=60 h=60 visible=false",
        "x=60 y=90 w=60 h=60 opacity=0",
    ] {
        assert!(!shows(&[&rect("other", attributes)]), "{attributes}");
    }
    let above = [glass(BLUR), rect("above", "x=60 y=90 w=60 h=60")].join("\n");
    assert!(exported(&above, "glass") == exported(&glass(BLUR), "glass"));
}

#[test]
fn every_met_layer_shows_with_its_strokes_and_effects() {
    let shadowed = "  rect \"S\" id=\"shadowed\" x=20 y=90 w=60 h=60 fill=#ff0000 {\n shadow x=30 y=0 blur=4 color=#000000\n }";
    let stroked = "  rect \"T\" id=\"stroked\" x=30 y=90 w=60 h=60 fill=#ff0000 {\n stroke #000000 weight=12 align=outside\n }";
    let (low, far) = (
        rect("low", "x=60 y=90 w=60 h=60"),
        rect("far", "x=300 y=90 w=60 h=60"),
    );
    for layer in [low.as_str(), shadowed, stroked] {
        assert!(shows(&[layer]), "{layer}");
    }
    assert!(!shows(&[&far]));
    // In their order: the red one hides the shadow and the stroke, or lies below them.
    let ordered = |layers: [&str; 3]| exported(&layers.join("\n"), "glass").0;
    let glass = glass(BLUR);
    assert!(ordered([stroked, &low, &glass]) != ordered([&low, stroked, &glass]));
}

#[test]
fn layers_below_an_ancestor_count_unless_an_opaque_fill_hides_them() {
    let board = |fill: &str, inner: &str| {
        let glass = glass(BLUR);
        format!(
            "  frame \"Board\" id=\"board\" x=1000 y=0 w=400 h=400 {fill} {{\n{inner}\n{glass}\n }}"
        )
    };
    let page = rect("page", "x=1060 y=90 w=60 h=60");
    let inner = rect("inner", "x=60 y=90 w=60 h=20");
    for (fill, shows_page) in [("", true), ("fill=#ffffff", false)] {
        let of = |layers: &[&str]| {
            let (png, named) = exported(&layers.join("\n"), "glass");
            assert!(named.is_empty(), "{fill}: {named:?}");
            png
        };
        let (bare, full) = (board(fill, ""), board(fill, &inner));
        assert!(of(&[&bare]) != of(&[&full]), "{fill}");
        assert_eq!(of(&[&bare]) != of(&[&page, &bare]), shows_page, "{fill}");
    }
}

#[test]
fn a_target_without_a_blur_keeps_nothing_of_the_layers_below_it() {
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    let kept = |effect: &str| {
        let below = rect("below", "x=60 y=90 w=60 h=60");
        let hidden = rect("hidden", "x=60 y=90 w=60 h=60 visible=false");
        // The import loads the first layer with a binding whatever the target is.
        let first = rect("first", "x=300 y=90 w=60 h=60 opacity=$none");
        let bound = rect("bound", "x=60 y=90 w=60 h=60 opacity=$none");
        let unseen = rect("unseen", "x=60 y=90 w=60 h=60 visible=false opacity=$none");
        let layers = [below, hidden, first, bound, unseen, glass(effect)];
        let (_dir, _engine, bytes) = workspace(&layers.join("\n"));
        let targets = ["glass"];
        let scope = RenderScope::for_targets(Some(&targets), false, Some(1.0));
        let source = FigImportSource::Bytes(&bytes);
        let (doc, _assets) =
            import_fig_for_render(source, scope, &budget, &limits).expect("import");
        let is_loaded = doc.nodes.contains_key(&NodeId::new("below"));
        assert_eq!(is_loaded, effect == BLUR, "{effect}");
        let preserved = doc.preserved.as_ref().expect("preserved");
        let message = preserved.wire_store.render_only.as_ref().expect("message");
        let layers = &message.render_facts().unloaded_layers;
        let page = NodeId::new(doc.pages[0].id.as_str());
        let names: Vec<_> = layers
            .on_page(&page)
            .map(|layer| (layer.id.as_str().to_owned(), layer.may_be_hidden))
            .collect();
        assert!(layers.on_page(&page).all(|l| l.guid != WireGuid::default()));
        assert_eq!(layers.is_empty(), layers.heap_bytes() == 0);
        names
    };
    // Both layers that the glass overlaps are loaded, so none is left to name.
    assert!(kept(BLUR).is_empty());
    assert!(kept("blur 6").is_empty());
}

/// A frame left of the glass, whose own box does not reach it, with `children` at up to 60 units.
fn left(attributes: &str, children: &str) -> String {
    format!("  frame \"Left\" id=\"left\" x=20 y=90 w=60 h=60 {attributes} {{\n{children}\n }}")
}

#[test]
fn what_sticks_out_of_a_lower_layer_counts_as_if_it_were_loaded() {
    let shadow = "  frame \"In\" id=\"in\" x=5 y=5 w=50 h=50 {\n rect \"R\" id=\"r\" w=50 h=50 fill=#ff0000 {\n shadow x=0 y=0 blur=40 color=#000000\n }\n }";
    let wide = rect("wide", "x=10 y=0 w=90 h=20");
    let turned = rect("turned", "x=60 y=10 w=60 h=10 rotation=-30");
    let small = rect("small", "x=10 y=0 w=20 h=20");
    let gone = rect("gone", "x=10 y=0 w=90 h=20 visible=false");
    for (attributes, child, is_shown) in [
        ("", shadow, true),
        ("", wide.as_str(), true),
        ("", turned.as_str(), true),
        ("", small.as_str(), false),
        ("", gone.as_str(), false),
        ("clip=true", wide.as_str(), false),
        ("visible=false", wide.as_str(), false),
    ] {
        let is_seen = shows(&[&left(attributes, child)]);
        assert_eq!(is_seen, is_shown, "{attributes} {child}");
    }
    // A blur of the layer spreads its children as well.
    let blurred = format!("{}\n blur 25", rect("close", "x=20 y=0 w=50 h=20"));
    let layers = [left("", &blurred), glass(BLUR)].join("\n");
    // What it spreads lies beside the export, whose canvas holds none of it.
    assert_eq!(exported(&layers, "glass").1, ["left"]);
}

#[test]
fn content_of_an_instance_that_does_not_clip_is_reported_as_a_possibility() {
    let messages = |attributes: &str| {
        let part = rect("part", "x=0 y=0 w=20 h=20");
        let master =
            format!("  component \"Chip\" id=\"chip\" x=900 y=900 w=20 h=20 {{\n{part}\n }}");
        let holder = left(
            attributes,
            "  instance id=\"use\" component=\"chip\" x=5 y=5",
        );
        let (_dir, engine, _) = workspace(&[holder, glass(BLUR), master].join("\n"));
        let result = engine.render_direct("doc.fig", Some("glass"), &RenderRequest::default());
        let found = incomplete(&result.expect("render").output.diagnostics);
        found
            .into_iter()
            .map(|diag| diag.message)
            .collect::<Vec<_>>()
    };
    let found = messages("");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains(" may meet "), "{found:?}");
    assert!(messages("clip=true").is_empty());
}
