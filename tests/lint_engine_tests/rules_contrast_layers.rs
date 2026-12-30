//! Contrast against everything painted below and above a text, not only its ancestors.

use akort_design::engine::DesignEngine;
use akort_design::ir::{LintIssue, LintSeverity};
use akort_design::lint::RULE_WCAG_CONTRAST;
use tempfile::TempDir;

use crate::common::config_only;

const PHOTO: &[u8] = include_bytes!(
    "../fixtures/first_version_project/assets/7cb78957faaa62b71d5817708932e11535e1d9d5c824dfc0496b214567aa576f.png"
);
const PHOTO_HASH: &str = "7cb78957faaa62b71d5817708932e11535e1d9d5c824dfc0496b214567aa576f";

/// The contrast issues of a document with these top-level blocks.
fn lint(blocks: &str) -> Vec<LintIssue> {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir(dir.path().join("assets")).expect("assets");
    let photo = dir.path().join(format!("assets/{PHOTO_HASH}.png"));
    std::fs::write(photo, PHOTO).expect("write image");
    let source = format!("design \"D\" version=1 {{\n{blocks}\n}}\n");
    std::fs::write(dir.path().join("d.akdesign"), &source).expect("write design");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine.lint("d.akdesign", &config_only(RULE_WCAG_CONTRAST), None, None);
    report.unwrap_or_else(|e| panic!("{e}\n{source}")).issues
}

/// The contrast issues of a white artboard with these layers.
fn on_white(layers: &[String]) -> Vec<LintIssue> {
    let layers = layers.join("\n");
    lint(&format!(
        "artboard \"Screen\" id=\"screen\" x=600 w=400 h=200 fill=#ffffff {{\n{layers}\n}}"
    ))
}

/// A text whose letters fill about 90 by 14 units.
fn text_at(x: i32, y: i32, color: &str) -> String {
    format!(
        "text \"Readable text\" id=\"label\" x={x} y={y} w=92 h=17 font=\"Inter\" size=14 fill={color} color={color} auto-resize=width-and-height"
    )
}

fn text(color: &str) -> String {
    text_at(40, 40, color)
}

fn rect(name: &str, [x, y, w, h]: [i32; 4], attrs: &str) -> String {
    let id = name.to_lowercase();
    format!("rect \"{name}\" id=\"{id}\" x={x} y={y} w={w} h={h} {attrs}")
}

fn group(name: &str, attrs: &str, children: &str) -> String {
    let id = name.to_lowercase();
    format!("frame \"{name}\" id=\"{id}\" x=20 y=20 w=200 h=60 {attrs} {{\n{children}\n}}")
}

const COVER: [i32; 4] = [20, 20, 200, 60];

#[track_caller]
fn assert_passes(layers: &[String]) {
    let found = on_white(layers);
    assert!(found.is_empty(), "{found:?}");
}

#[track_caller]
fn assert_issue(found: &[LintIssue], severity: LintSeverity, parts: &[&str]) {
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].severity, severity, "{found:?}");
    for part in parts {
        assert!(found[0].message.contains(part), "`{part}` in {found:?}");
    }
}

#[track_caller]
fn assert_fails(layers: &[String], parts: &[&str]) {
    assert_issue(&on_white(layers), LintSeverity::Error, parts);
}

/// The text is hidden entirely, which may be meant, as below an open dialog.
#[track_caller]
fn assert_hidden(layers: &[String], parts: &[&str]) {
    assert_issue(&on_white(layers), LintSeverity::Warning, parts);
}

#[track_caller]
fn assert_undetermined(layers: &[String], parts: &[&str]) {
    let found = on_white(layers);
    assert_issue(&found, LintSeverity::Info, &["contrast not determined"]);
    assert_issue(&found, LintSeverity::Info, parts);
}

#[test]
fn light_text_on_a_dark_sibling_passes_and_dark_text_fails() {
    let dark = rect("Panel", COVER, "fill=#111111");
    assert_passes(&[dark.clone(), text("#ffffff")]);
    assert_fails(&[dark, text("#222222")], &["bg #111111"]);
    assert_fails(&[text("#ffffff")], &["bg #ffffff"]);
}

#[test]
fn an_opaque_layer_above_hides_the_text_and_is_named() {
    let cover = rect("Curtain", COVER, "fill=#3366ff");
    let hidden = ["1.00:1", "layer `Curtain` covers it"];
    assert_hidden(&[text("#000000"), cover.clone()], &hidden);
    let nested = group("Row", "", &text_at(20, 20, "#000000"));
    assert_hidden(&[nested, cover], &hidden);
    let half = rect("Curtain", [80, 20, 200, 60], "fill=#3366ff");
    let partly = ["layer `Curtain` covers part of it"];
    assert_fails(&[text("#000000"), half], &partly);
}

#[test]
fn a_translucent_layer_above_tints_text_and_background() {
    let faint = rect("Veil", COVER, "fill=#ffffff20");
    assert_passes(&[text("#000000"), faint]);
    // Black under 80% white is #cccccc, on a background that stays white.
    let veil = rect("Veil", COVER, "fill=#ffffffcc");
    assert_fails(&[text("#000000"), veil], &["fg #cccccc", "bg #ffffff"]);
    let scrim = rect("Veil", COVER, "fill=#000000 opacity=0.8");
    assert_fails(&[text("#000000"), scrim], &["fg #000000", "bg #333333"]);
}

#[test]
fn layers_that_show_nothing_over_the_text_do_not_count() {
    for attrs in [
        "fill=#111111 visible=false",
        "fill=#111111 opacity=0",
        "fill=#11111100",
    ] {
        assert_passes(&[text("#000000"), rect("Ghost", COVER, attrs)]);
    }
    let beside = rect("Beside", [200, 20, 100, 60], "fill=#000000");
    let below = rect("Below", [20, 57, 200, 60], "fill=#000000");
    assert_passes(&[text("#000000"), beside, below]);
    let wide = rect("Wide", [-200, 0, 260, 60], "fill=#000000");
    let window = |clip: &str| {
        format!("frame \"Window\" id=\"window\" x=200 y=20 w=60 h=60 {clip} {{\n{wide}\n}}")
    };
    assert_passes(&[text("#000000"), window("clip=true")]);
    assert_hidden(&[text("#000000"), window("")], &["layer `Wide` covers it"]);
}

#[test]
fn each_color_under_a_text_counts() {
    let half = rect("Half", [20, 20, 70, 60], "fill=#111111");
    assert_fails(&[half.clone(), text("#000000")], &["bg #111111"]);
    assert_fails(&[half, text("#ffffff")], &["bg #ffffff"]);
    let grey = rect("Half", [20, 20, 70, 60], "fill=#dddddd");
    assert_passes(&[grey, text("#000000")]);
}

#[test]
fn a_box_far_wider_than_its_letters_is_judged_where_they_are() {
    let label = |x: i32| {
        format!(
            "text \"OK\" id=\"label\" x={x} y=40 w=360 h=20 font=\"Inter\" size=14 fill=#ffffff color=#ffffff align=center"
        )
    };
    let button = rect("Button", [160, 30, 80, 40], "fill=#111111 radius=12");
    assert_passes(&[button.clone(), label(20)]);
    assert_fails(&[button, label(-100)], &["bg #ffffff"]);
}

#[test]
fn round_and_turned_layers_decide_only_where_they_surely_are() {
    let pill = rect("Pill", [28, 32, 116, 33], "fill=#111111 radius=16");
    assert_passes(&[pill, text("#ffffff")]);
    let tilted = rect("Tilted", COVER, "fill=#111111 rotation=30");
    let because = ["layer `Tilted`"];
    assert_undetermined(&[tilted.clone(), text("#ffffff")], &because);
    let big = rect("Tilted", [-100, -100, 400, 400], "fill=#111111 rotation=30");
    assert_passes(&[big, text("#ffffff")]);
    // Both colors it may stand on are light.
    let light = tilted.replace("#111111", "#eeeeee");
    assert_passes(&[light, text("#000000")]);
}

#[test]
fn an_image_leaves_the_contrast_undetermined_until_a_solid_covers_it() {
    let image = format!(
        "{} {{\nfill image \"{PHOTO_HASH}\"\n}}",
        rect("Photo", COVER, "")
    );
    let because = ["image", "layer `Photo`"];
    assert_undetermined(&[image.clone(), text("#000000")], &because);
    assert_undetermined(&[text("#000000"), image.clone()], &because);
    let solid = rect("Solid", COVER, "fill=#ffffff");
    assert_passes(&[image.clone(), solid, text("#000000")]);
    let glaze = rect("Glaze", COVER, "fill=#ffffff80");
    assert_undetermined(&[image, glaze, text("#000000")], &because);
}

#[test]
fn a_gradient_is_decided_only_if_all_of_its_colors_agree() {
    let gradient = |stops: &str| format!("{} {{\nfill linear({stops})\n}}", rect("Sky", COVER, ""));
    assert_passes(&[gradient("#000000 0, #333333 1"), text("#ffffff")]);
    let light = gradient("#eeeeee 0, #ffffff 1");
    assert_fails(&[light, text("#ffffff")], &["1.00:1"]);
    let mixed = gradient("#000000 0, #ffffff 1");
    assert_undetermined(&[mixed, text("#ffffff")], &["layer `Sky`"]);
    let own = text("#ffffff").replace("fill=#ffffff color=#ffffff", "")
        + " {\nfill linear(#000000 0, #ffffff 1)\n}";
    assert_undetermined(&[own], &["the text itself is painted with gradient"]);
}

#[test]
fn blend_modes_and_blurs_leave_the_contrast_undetermined() {
    for (attrs, effect, reason) in [
        ("fill=#eeeeee blend=multiply", "", "blend mode"),
        ("fill=#eeeeee80", "backdrop-blur 8", "background blur"),
        ("fill=#eeeeee", "blur 8", "layer blur"),
    ] {
        let layer = format!("{} {{\n{effect}\n}}", rect("Look", COVER, attrs));
        let because = [reason, "layer `Look`"];
        assert_undetermined(&[layer, text("#000000")], &because);
    }
}

#[test]
fn group_opacities_multiply() {
    let nested = |opacity: &str, label: &str| {
        let panel = rect("Panel", [0, 0, 200, 60], "fill=#000000");
        let inner = group("Inner", opacity, &panel).replace("x=20 y=20", "x=0 y=0");
        group("Outer", opacity, &format!("{inner}\n{label}"))
    };
    // The panel is black at 25%, and the text on it black at 50%.
    assert_fails(
        &[nested("opacity=0.5", &text_at(20, 20, "#000000"))],
        &["fg #808080", "bg #bfbfbf"],
    );
    let covered = ["layer `Panel` covers it"];
    assert_hidden(&[text("#000000"), nested("", "")], &covered);
    assert_passes(&[text("#000000"), nested("opacity=0.2", "")]);
}

#[test]
fn a_reversed_stack_paints_its_first_child_on_top() {
    let row = |first: &str, second: &str, attrs: &str| {
        let attrs = format!("layout=horizontal {attrs}");
        group("Row", &attrs, &format!("{first}\n{second}"))
    };
    let panel = rect("Panel", [0, 0, 200, 60], "fill=#111111 position=absolute");
    let label = text_at(20, 20, "#ffffff") + " position=absolute";
    assert_passes(&[row(&panel, &label, "")]);
    assert_passes(&[row(&label, &panel, "reverse-z=true")]);
    let covered = ["layer `Panel` covers it"];
    assert_hidden(&[row(&panel, &label, "reverse-z=true")], &covered);
}

#[test]
fn an_instance_counts_with_all_it_shows() {
    let back = rect("Back", [0, 0, 200, 60], "fill=#111111");
    let screen = |first: &str, second: &str| {
        lint(&format!(
            "component \"Plate\" id=\"plate\" w=200 h=60 {{\n{back}\n}}\nartboard \"Screen\" id=\"screen\" x=600 w=400 h=200 fill=#ffffff {{\n{first}\n{second}\n}}"
        ))
    };
    let plate = "instance \"Placed\" id=\"placed\" component=\"plate\" x=20 y=20";
    let found = screen(plate, &text("#ffffff"));
    assert!(found.is_empty(), "{found:?}");
    let found = screen(&text("#000000"), plate);
    assert_issue(&found, LintSeverity::Warning, &["layer `Back` covers it"]);
}

#[test]
fn a_mask_cuts_the_layers_behind_it() {
    let cut = |at: [i32; 4]| {
        let mask = rect("Stencil", at, "fill=#000000 mask=alpha");
        let cover = rect("Curtain", [0, 0, 200, 60], "fill=#3366ff");
        group("Cut", "", &format!("{mask}\n{cover}"))
    };
    assert_passes(&[text("#000000"), cut([150, 0, 50, 60])]);
    let covered = ["layer `Curtain` covers it"];
    assert_hidden(&[text("#000000"), cut([0, 0, 200, 60])], &covered);
}

/// A round window whose top left corner is cut off up to about (58, 58) from its own corner.
fn round_window(children: &str) -> String {
    format!(
        "frame \"Window\" id=\"window\" x=0 y=0 w=200 h=200 radius=100 clip=true {{\n{children}\n}}"
    )
}

/// A round mask of the same outline before `children`.
fn round_mask(kind: &str, children: &str) -> String {
    let mask = rect(
        "Stencil",
        [0, 0, 200, 200],
        &format!("radius=100 fill=#000000 mask={kind}"),
    );
    format!("frame \"Cut\" id=\"cut\" x=0 y=0 w=200 h=200 {{\n{mask}\n{children}\n}}")
}

#[test]
fn text_in_the_cut_off_corner_of_a_clip_or_a_mask_is_not_judged() {
    let corner = text_at(2, 2, "#ffffff").replace("Readable text", "Ab");
    let corner = corner.replace("w=92", "w=17");
    assert_passes(&[round_window(&corner)]);
    assert_passes(&[round_mask("alpha", &corner)]);
    assert_passes(&[round_mask("vector", &corner)]);
    let turned = "frame \"Window\" id=\"window\" x=100 y=50 w=100 h=100 rotation=45 clip=true {\n}";
    let beside = turned.replace("{\n}", &format!("{{\n{}\n}}", text_at(-90, -40, "#ffffff")));
    assert_passes(&[beside]);
}

#[test]
fn partly_clipped_text_is_judged_on_what_shows() {
    let edge = |color: &str| text_at(20, 20, color);
    for cut in [round_window, |inner: &str| round_mask("alpha", inner)] {
        assert_fails(&[cut(&edge("#ffffff"))], &["bg #ffffff"]);
        assert_passes(&[cut(&edge("#000000"))]);
    }
    // Only the dark fill of the window lies behind the letters that show.
    let dark = |inner: &str| round_window(inner).replace("clip=true", "clip=true fill=#111111");
    assert_passes(&[dark(&edge("#ffffff"))]);
    assert_fails(&[dark(&edge("#222222"))], &["bg #111111"]);
}

#[test]
fn a_mask_without_a_plain_outline_never_makes_an_error() {
    let star = "star \"Stencil\" id=\"stencil\" x=0 y=0 w=200 h=60 fill=#000000 mask=alpha";
    let cut = group(
        "Cut",
        "",
        &format!("{star}\n{}", text_at(20, 20, "#ffffff")),
    );
    assert_undetermined(&[cut], &["mask", "layer `Stencil`"]);
}

#[test]
fn a_translucent_layer_that_causes_the_failure_is_named() {
    let hint = |found: &[LintIssue]| found[0].fix_hint.clone().unwrap_or_default();
    let veil = rect("Veil", COVER, "fill=#000000cc");
    let faint = rect("Tint", COVER, "fill=#00000008");
    let nested = group("Overlay", "", &veil.replace("x=20 y=20", "x=0 y=0"));
    for above in [
        vec![veil.clone()],
        vec![nested],
        vec![
            faint.clone(),
            veil.clone(),
            faint.clone().replace("Tint", "Top").replace("tint", "top"),
        ],
    ] {
        let found = on_white(&[vec![text("#000000")], above].concat());
        assert_issue(&found, LintSeverity::Error, &["layer `Veil`"]);
        assert!(hint(&found).contains("move `Veil` away"), "{found:?}");
    }
    // Light grey on white fails without the tint as well.
    let found = on_white(&[text("#dddddd"), faint]);
    assert_issue(&found, LintSeverity::Error, &["bg #"]);
    assert!(!found[0].message.contains("layer"), "{found:?}");
    assert!(hint(&found).starts_with("Adjust foreground"), "{found:?}");
    // The group that fades the text is no layer above it.
    let faded = group("Faded", "opacity=0.3", &text_at(20, 20, "#000000"));
    assert!(hint(&on_white(&[faded])).starts_with("Adjust foreground"));
}
