//! Text of a component definition without a fill is judged where the component is placed.

use akort_design::engine::DesignEngine;
use akort_design::ir::LintSeverity;
use akort_design::lint::RULE_WCAG_CONTRAST;
use tempfile::TempDir;

use crate::common::config_only;

const LIGHT_TEXT: &str = r##"text "Label" id="label" x=8 y=8 w=100 h=20 font="Inter" size=14 fill=#f0f0f0 color=#f0f0f0"##;

const PHOTO: &[u8] = include_bytes!(
    "../fixtures/first_version_project/assets/7cb78957faaa62b71d5817708932e11535e1d9d5c824dfc0496b214567aa576f.png"
);

/// Messages of the contrast errors of a document with these top-level blocks.
fn contrast(body: &str) -> Vec<String> {
    contrast_as(body, LintSeverity::Error)
}

/// Messages of the contrast issues, which all have this severity.
fn contrast_as(body: &str, severity: LintSeverity) -> Vec<String> {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("photo.png"), PHOTO).expect("write image");
    let source = format!("design \"D\" version=1 {{\n{body}\n}}\n");
    std::fs::write(dir.path().join("d.akdesign"), source).expect("write design");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine
        .lint("d.akdesign", &config_only(RULE_WCAG_CONTRAST), None, None)
        .expect("lint");
    let issues = report.issues.into_iter();
    issues
        .map(|issue| {
            assert_eq!(issue.rule, RULE_WCAG_CONTRAST);
            assert_eq!(issue.severity, severity);
            issue.message
        })
        .collect()
}

fn component(attrs: &str, children: &str) -> String {
    format!("component \"Chip\" id=\"chip\" w=120 h=40 {attrs} {{\n{children}\n}}")
}

fn placed_on(fill: &str) -> String {
    format!(
        "artboard \"Screen\" id=\"screen\" x=200 w=300 h=200 fill={fill} {{\ninstance \"Placed\" id=\"placed\" component=\"chip\" x=20 y=20\n}}"
    )
}

#[track_caller]
fn assert_one(body: &str, backdrop: &str) {
    let found = contrast(body);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains(&format!("bg {backdrop}")), "{found:?}");
}

#[track_caller]
fn assert_none(body: &str) {
    assert_eq!(contrast(body), Vec::<String>::new());
}

#[test]
fn a_component_without_a_fill_is_judged_where_it_is_placed() {
    let chip = component("", LIGHT_TEXT);
    assert_none(&chip);
    assert_none(&format!("{chip}\n{}", placed_on("#111111")));
    // The definition alone gives nothing, so this one comes from the instance.
    assert_one(&format!("{chip}\n{}", placed_on("#eeeeee")), "#eeeeee");
    let nested = component(
        "",
        &format!("frame \"Row\" id=\"row\" w=110 h=30 {{\n{LIGHT_TEXT}\n}}"),
    );
    assert_none(&nested);
}

#[test]
fn fills_that_draw_nothing_leave_the_backdrop_unknown() {
    for fill in [
        "fill #ffffff visible=false",
        "fill #ffffff00",
        "fill linear(#ffffff00 0, #ffffff00 1)",
    ] {
        assert_none(&component("", &format!("{fill}\n{LIGHT_TEXT}")));
    }
}

#[test]
fn a_component_with_any_visible_fill_is_still_reported() {
    assert_one(&component("fill=#ffffff", LIGHT_TEXT), "#ffffff");
    assert_one(&component("fill=#ffffff80", LIGHT_TEXT), "#ffffff");
    for fill in [
        "fill linear(#ffffff 0, #eeeeee 1)",
        "fill radial(#ffffff 0, #eeeeee 1)",
    ] {
        let chip = component("", &format!("{fill}\n{LIGHT_TEXT}"));
        assert_one(&chip, "#eeeeee");
    }
}

#[test]
fn a_fill_from_a_token_or_a_shared_style_is_still_reported() {
    let tokens = "tokens \"T\" {\ncolor paper = #eeeeee\n}";
    let chip = component("fill=$paper", LIGHT_TEXT);
    assert_one(&format!("{tokens}\n{chip}"), "#eeeeee");
    let chip = component("fill=@Surface", LIGHT_TEXT);
    let solid = "styles {\npaint \"Surface\" fill=#eeeeee\n}";
    assert_one(&format!("{solid}\n{chip}"), "#eeeeee");
    let gradient = "styles {\npaint \"Surface\" {\nfill linear(#ffffff 0, #eeeeee 1)\n}\n}";
    assert_one(&format!("{gradient}\n{chip}"), "#eeeeee");
}

/// The renderers take a bound colour's own alpha, so a shared fill of opacity 0 is still drawn.
#[test]
fn a_shared_fill_whose_token_replaces_its_opacity_is_still_reported() {
    let shared = "tokens \"T\" {\ncolor paper = #eeeeee\n}\nstyles {\npaint \"Surface\" {\nfill $paper opacity=0\n}\n}";
    let chip = component("fill=@Surface", LIGHT_TEXT);
    let found = contrast(&format!("{shared}\n{chip}"));
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn a_stroke_style_is_not_a_backdrop() {
    let styles = "styles {\npaint \"Outline\" fill=#333333\n}";
    let chip = component("stroke=@Outline", LIGHT_TEXT);
    assert_none(&format!("{styles}\n{chip}"));
}

#[test]
fn text_on_a_filled_child_is_still_reported() {
    let row = format!("frame \"Row\" id=\"row\" w=110 h=30 fill=#eeeeee {{\n{LIGHT_TEXT}\n}}");
    assert_one(&component("", &row), "#eeeeee");
}

#[test]
fn text_on_an_image_without_fills_is_undetermined() {
    let photo = format!("image \"photo.png\" id=\"photo\" w=110 h=30 {{\n{LIGHT_TEXT}\n}}");
    let found = contrast_as(&component("", &photo), LintSeverity::Info);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("contrast not determined: image"));
}

#[test]
fn an_explicit_page_background_is_still_reported() {
    let chip = component("", LIGHT_TEXT);
    for bg in ["#ffffff", "#eeeeee"] {
        let page = format!("page \"Main\" id=\"main\" bg={bg} {{\n{chip}\n}}");
        assert_one(&page, bg);
    }
    assert_none(&format!("page \"Main\" id=\"main\" {{\n{chip}\n}}"));
}

#[test]
fn other_roots_without_a_fill_are_still_reported() {
    for kind in ["artboard", "frame", "section"] {
        let root = format!("{kind} \"Root\" id=\"root\" w=120 h=40 {{\n{LIGHT_TEXT}\n}}");
        let page = format!("page \"Main\" id=\"main\" {{\n{root}\n}}");
        assert_one(&page, "#ffffff");
    }
    let chip = component("", LIGHT_TEXT);
    let screen = placed_on("#111111").replace(" fill=#111111", "");
    assert_one(&format!("{chip}\n{screen}"), "#ffffff");
}

#[test]
fn a_span_follows_the_same_rule() {
    let text = r##"text "Dark light" id="label" x=8 y=8 w=100 h=20 font="Inter" size=14 color=#808080 {
      span start=0 end=10 font="Inter" size=14 color=#f0f0f0
    }"##;
    let chip = component("", text);
    assert_none(&chip);
    assert_none(&format!("{chip}\n{}", placed_on("#111111")));
    for body in [
        format!("{chip}\n{}", placed_on("#eeeeee")),
        component("fill=#eeeeee", text),
    ] {
        let found = contrast(&body);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("span[0]"), "{found:?}");
        assert!(found[0].contains("bg #eeeeee"), "{found:?}");
    }
}

#[test]
fn a_variant_inherits_the_fill_of_its_set_or_of_its_host() {
    let set = |set_fill: &str, variant_fill: &str| {
        format!(
            "component-set \"Btn\" id=\"chip\" w=200 h=80 {set_fill} {{\ncomponent \"size=sm\" id=\"sm\" w=120 h=40 {variant_fill} {{\n{LIGHT_TEXT}\n}}\n}}"
        )
    };
    assert_none(&set("", ""));
    assert_one(&set("fill=#eeeeee", ""), "#eeeeee");
    assert_one(&set("", "fill=#eeeeee"), "#eeeeee");
    assert_none(&format!("{}\n{}", set("", ""), placed_on("#111111")));
    let on_light = format!("{}\n{}", set("", ""), placed_on("#eeeeee"));
    assert_one(&on_light, "#eeeeee");
}
