//! Input that the renderer ignores is reported by `check`, `render` and `render --direct`.

use akort_design::assets::ValidationMode;
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{CapabilityDiagnostic, LintIssue, LintSeverity, RenderBackend};
use tempfile::TempDir;

const FILE: &str = "main.akd";
const TARGET: (&str, &str) = ("OverrideTargetNotFound", "override-target-not-found");
const HIDDEN: (&str, &str) = ("OverrideTargetNotShown", "override-target-not-shown");
const FIELD: (&str, &str) = ("UnknownBindField", "unknown-bind-field");
const TOKEN: (&str, &str) = ("TokenTypeMismatch", "token-type-mismatch");
const GRADIENT: (&str, &str) = (
    "GradientInterpolationNotDrawn",
    "gradient-interpolation-not-drawn",
);
const PROP: (&str, &str) = ("OverridePropertyMissing", "override-property-missing");
const GLASS: (&str, &str) = ("GlassNotDrawn", "glass-not-drawn");
const BOOLEAN: (&str, &str) = ("BooleanNotScaled", "boolean-not-scaled");
const ALL: [(&str, &str); 8] = [PROP, TARGET, HIDDEN, FIELD, TOKEN, GRADIENT, GLASS, BOOLEAN];

const TOKENS: &str = r#"tokens "T" modes=[light, dark] {
    float half = 0.5
    color ink = #000000
    string label = "Hi"
    bool shown = true
    color alias = $ink
  }"#;
const CHIP: &str = r#"component "Chip" id="chip" w=80 h=32 fill=#e5e7eb {
    text "Label" id="chip.label" size=14 fill=#000000
  }"#;

/// `(code, node, message)` of one finding.
type Found = (String, Option<String>, String);

fn project(source: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(FILE), source).expect("source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn design(components: &str, screen: &str) -> String {
    format!(
        "design \"M\" version=1 {{\n  {TOKENS}\n  {components}\n  artboard \"Screen\" id=\"s\" y=200 w=100 h=100 fill=#ffffff {{\n    {screen}\n  }}\n}}\n"
    )
}

fn checked(engine: &DesignEngine) -> Vec<LintIssue> {
    let report = engine
        .check(FILE, ValidationMode::LosslessImport)
        .expect("check");
    let issues = report.lint.issues.into_iter();
    issues
        .filter(|issue| ALL.iter().any(|(_, rule)| *rule == issue.rule))
        .collect()
}

fn drawn(engine: &DesignEngine, is_direct: bool) -> Vec<CapabilityDiagnostic> {
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let result = if is_direct {
        engine.render_direct(FILE, Some("s"), &req)
    } else {
        engine.render(FILE, Some("s"), &req)
    };
    let found = result.expect("render").output.diagnostics.into_iter();
    found
        .filter(|diag| ALL.iter().any(|(code, _)| *code == diag.code))
        .collect()
}

/// What all three report, after checking that they agree and that a second render from the cache does too.
fn reported(source: &str) -> Vec<Found> {
    let (_dir, engine) = project(source);
    let mut lint: Vec<Found> = checked(&engine)
        .into_iter()
        .map(|issue| {
            let code = ALL.iter().find(|(_, rule)| *rule == issue.rule);
            (code.unwrap().0.to_owned(), issue.node_id, issue.message)
        })
        .collect();
    lint.sort();
    for is_direct in [false, false, true] {
        let found = drawn(&engine, is_direct).into_iter();
        let mut found: Vec<Found> = found
            .map(|diag| (diag.code, diag.node_id, diag.message))
            .collect();
        found.sort();
        assert_eq!(found, lint, "direct={is_direct}");
    }
    lint
}

fn only(source: &str, (code, _): (&str, &str), node: &str) -> String {
    let found = reported(source);
    let [(own, id, message)] = found.as_slice() else {
        panic!("expected one finding, got {found:#?}");
    };
    assert_eq!((own.as_str(), id.as_deref()), (code, Some(node)));
    message.clone()
}

#[test]
fn an_override_without_a_target_is_reported() {
    let source = |ov: &str| design(CHIP, &format!("instance \"chip\" id=\"s.c\" {{ {ov} }}"));
    assert_eq!(
        only(&source(r#"override "nope" text="x""#), TARGET, "s.c"),
        "override target `nope` matches no layer of component `Chip` (`chip`); the override is ignored"
    );
    let close = only(&source(r#"override "chip.lable" text="x""#), TARGET, "s.c");
    assert!(close.ends_with("did you mean `chip.label`?"), "{close}");
    let name = only(&source(r#"override "Label" text="x""#), TARGET, "s.c");
    assert!(name.ends_with("did you mean `chip.label`?"), "{name}");
    let prop = only(&source(r#"override "@prop:gone" text="x""#), PROP, "s.c");
    assert_eq!(
        prop,
        "override `@prop:gone` has no effect: the component there has no property `gone`"
    );
    let untied = r#"component "Tag" id="tag" w=80 h=24 { prop "tone" type=text default="a" }"#;
    let screen = r#"instance "tag" id="s.c" { override "@prop:tone" text="b" }"#;
    let untied = only(&design(untied, screen), PROP, "s.c");
    assert!(untied.contains("no layer there takes"), "{untied}");
    let nested = only(
        &source(r#"override "chip.x/deep" visible=false"#),
        TARGET,
        "s.c",
    );
    assert!(nested.contains("`chip.x/deep`"), "{nested}");
    let root = only(&source(r#"override "chip" opacity=0.5"#), TARGET, "s.c");
    assert!(root.contains("only `fill` has an effect"), "{root}");
    let property = only(&source(r#"override Size="lg""#), TARGET, "s.c");
    assert!(property.contains("no property or layer"), "{property}");
}

#[test]
fn overrides_that_reach_something_are_not_reported() {
    let components = format!(
        r#"{CHIP}
  component "Row" id="row" x=100 w=80 h=64 {{
    prop "label" type=text default="New"
    text "Free" id="row.free" size=14 fill=#000000 {{ prop-ref TEXT_DATA="label" }}
    frame "Box" id="row.box" w=80 h=32 {{ instance "chip" id="row.chip" {{ override "chip.label" text="a" }} }}
  }}
  component-set "Tag" id="tag" y=100 w=200 h=32 {{
    component "State=Off" id="tag.off" w=80 h=32 {{ text "Off" id="tag.off.t" size=14 fill=#000000 }}
    component "State=On" id="tag.on" x=100 w=80 h=32 {{ text "On" id="tag.on.t" size=14 fill=#000000 }}
  }}"#
    );
    let screen = r##"instance "row" id="s.row" {
      override "row.free" text="x"
      override "row.box/row.chip/chip.label" text="b"
      override "row.chip" visible=true
    }
    instance "chip" id="s.chip" { override "chip" fill=#ff0000
      override "chip" fill=#00ff00
      override "chip.label" fill=$ink }
    instance "tag" id="s.tag" { override State="On"
      override "tag.on.t" text="y" }"##;
    assert_eq!(reported(&design(&components, screen)), []);
}

#[test]
fn a_layer_of_another_variant_is_only_a_warning() {
    let set = r#"component-set "Tag" id="tag" w=200 h=32 {
    component "State=Off" id="tag.off" w=80 h=32 { text "Off" id="tag.off.t" size=14 fill=#000000 }
    component "State=On" id="tag.on" x=100 w=80 h=32 { text "On" id="tag.on.t" size=14 fill=#000000 }
  }"#;
    let screen = r#"instance "tag" id="s.tag" { override "tag.on.t" text="y" }"#;
    let source = design(set, screen);
    let message = only(&source, HIDDEN, "s.tag");
    assert!(message.contains("does not show"), "{message}");
    let (_dir, engine) = project(&source);
    assert_eq!(checked(&engine)[0].severity, LintSeverity::Warning);
}

#[test]
fn an_override_inside_a_component_is_reported_once() {
    let components = format!(
        r#"{CHIP}
  component "Row" id="row" x=100 w=80 h=64 {{
    instance "chip" id="row.chip" {{ override "nope" text="a" }}
  }}"#
    );
    let shown_with_outer_overrides = r#"instance "row" id="s.a" { override "row.chip/chip.label" text="1" }
    instance "row" id="s.b" { override "row.chip/chip.label" text="2" }"#;
    only(
        &design(&components, shown_with_outer_overrides),
        TARGET,
        "row.chip",
    );
}

#[test]
fn components_that_no_page_shows_are_checked_too() {
    let source = format!(
        "design \"M\" version=1 {{\n  internal-components {{\n  {CHIP}\n  component \"Row\" id=\"row\" x=100 w=80 h=64 {{\n    instance \"chip\" id=\"row.chip\" {{ override \"nope\" text=\"a\" }}\n  }}\n  }}\n  artboard \"Screen\" id=\"s\" w=100 h=100 fill=#ffffff {{}}\n}}\n"
    );
    let (_dir, engine) = project(&source);
    let issues = checked(&engine);
    assert_eq!(issues.len(), 1, "{issues:#?}");
    assert_eq!(issues[0].node_id.as_deref(), Some("row.chip"));
    assert_eq!(drawn(&engine, false).len(), 1);
    assert_eq!(drawn(&engine, true), [], "the target does not use it");
}

#[test]
fn a_property_is_found_by_name_and_by_id_in_both_paths() {
    let badge = |name: &str, link: &str| {
        format!(
            r##"component "Badge" id="badge" w=80 h=24 {{
    prop "{name}" type=text default="New"
    text "New" id="badge.label" size=14 fill=#000000 {{ prop-ref TEXT_DATA="{link}" }}
  }}"##
        )
    };
    let screen = |ov: &str| format!("instance \"badge\" id=\"s.b\" {{ {ov} }}");
    let pixels = |name: &str, link: &str, ov: &str| {
        let source = design(&badge(name, link), &screen(ov));
        assert_eq!(reported(&source), [], "{name} {link} {ov}");
        let (_dir, engine) = project(&source);
        let req = RenderRequest {
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        };
        let compiled = engine.render(FILE, Some("s"), &req).expect("render");
        let direct = engine.render_direct(FILE, Some("s"), &req).expect("direct");
        assert_eq!(
            compiled.output.png_bytes, direct.output.png_bytes,
            "{name} {link} {ov}"
        );
        direct.output.png_bytes
    };
    let default = pixels("label#1:5", "1:5", "");
    let hot = pixels("label#1:5", "1:5", r#"override "badge.label" text="Hot""#);
    assert_ne!(default, hot);
    let by_name = r#"override "@prop:label" text="Hot""#;
    assert_eq!(pixels("label#1:5", "1:5", by_name), hot);
    assert_eq!(pixels("label", "label", by_name), hot);
    let by_id = r#"override "@prop:1:5" text="Hot""#;
    assert_eq!(pixels("label#1:5", "1:5", by_id), hot);
}

/// The picture of the screen, which must be the same with and without `--direct`, and nothing reported about it.
fn agreed_pixels(source: &str) -> Vec<u8> {
    assert_eq!(reported(source), [], "{source}");
    let (_dir, engine) = project(source);
    same_pixels(&engine)
}

fn same_pixels(engine: &DesignEngine) -> Vec<u8> {
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let compiled = engine.render(FILE, Some("s"), &req).expect("render");
    let direct = engine.render_direct(FILE, Some("s"), &req).expect("direct");
    assert_eq!(compiled.output.png_bytes, direct.output.png_bytes);
    direct.output.png_bytes
}

const TAGS: &str = r##"component-set "Tag" id="tag" w=200 h=32 {
    prop "label#1:5" type=text default="Off"
    component "State=Off" id="tag.off" w=80 h=32 { text "Off" id="tag.off.t" size=14 fill=#000000 { prop-ref TEXT_DATA="1:5" } }
    component "State=On" id="tag.on" x=100 w=80 h=32 { text "On" id="tag.on.t" size=14 fill=#000000 { prop-ref TEXT_DATA="1:5" } }
  }
  component "Row" id="row" y=100 w=80 h=32 { instance "tag.on" id="row.tag" }"##;

#[test]
fn a_property_of_the_set_is_found_from_a_variant() {
    for (component, by_name, by_layer) in [
        ("tag.on", "@prop:label", "tag.on.t"),
        ("tag", "@prop:label", "tag.off.t"),
        ("row", "row.tag/@prop:label", "row.tag/tag.on.t"),
    ] {
        let shown = |ov: &str| {
            let screen = format!("instance \"{component}\" id=\"s.i\" {{ {ov} }}");
            agreed_pixels(&design(TAGS, &screen))
        };
        let named = shown(&format!("override \"{by_name}\" text=\"WWWW\""));
        assert_ne!(named, shown(""), "{component}");
        let direct = shown(&format!("override \"{by_layer}\" text=\"WWWW\""));
        assert_eq!(named, direct, "{component}");
    }
}

#[test]
fn a_property_of_the_set_is_found_after_an_import() {
    let screen = r#"instance "tag.on" id="s.a" {}
    instance "row" id="s.b" y=50 {}"#;
    let (dir, engine) = project(&design(TAGS, screen));
    let (built, _) = engine
        .compile_to_fig_reported(FILE, None, None)
        .expect("build");
    let dir = dir.path();
    std::fs::copy(dir.join(&built.path), dir.join("built.fig")).expect("copy");
    std::fs::remove_file(dir.join(FILE)).expect("old source");
    engine.import("built.fig", FILE).expect("import");
    let text = std::fs::read_to_string(dir.join(FILE)).expect("imported");
    let before = same_pixels(&engine);
    let mut edited = text;
    for (id, target) in [("s.a", "@prop:label"), ("s.b", "row.tag/@prop:label")] {
        let at = edited.find(&format!("id=\"{id}\"")).expect("instance");
        let end = at + edited[at..].find(['{', '\n']).expect("end of the header");
        let line = format!("override \"{target}\" text=\"WWWW\"");
        if edited[end..].starts_with('{') {
            edited.insert_str(end + 1, &format!("\n{line}\n"));
        } else {
            edited.insert_str(end, &format!(" {{\n{line}\n}}"));
        }
    }
    std::fs::write(dir.join(FILE), edited).expect("edit");
    assert_eq!(checked(&engine), []);
    assert_ne!(same_pixels(&engine), before);
}

#[test]
fn a_property_name_may_hold_a_slash() {
    let components = r##"component "Badge" id="badge" w=80 h=24 {
    prop "label/primary" type=text default="New"
    text "New" id="badge.label" size=14 fill=#000000 { prop-ref TEXT_DATA="label/primary" }
  }
  component "Row" id="row" y=40 w=80 h=32 { instance "badge" id="row.badge" }"##;
    for (component, target) in [
        ("badge", "@prop:label/primary"),
        ("row", "row.badge/@prop:label/primary"),
    ] {
        let source = |ov: &str| {
            let screen = format!("instance \"{component}\" id=\"s.i\" {{ {ov} }}");
            design(components, &screen)
        };
        let set = agreed_pixels(&source(&format!("override \"{target}\" text=\"x\"")));
        assert_ne!(set, agreed_pixels(&source("")), "{target}");
        let gone = target.replace("primary", "gone");
        let message = only(
            &source(&format!("override \"{gone}\" text=\"x\"")),
            PROP,
            "s.i",
        );
        assert_eq!(
            message,
            format!(
                "override `{gone}` has no effect: the component there has no property `label/gone`"
            )
        );
    }
}

#[test]
fn an_unknown_bind_field_is_reported() {
    let source = |bind: &str| design("", &format!("rect \"R\" id=\"s.r\" w=10 h=10 {{ {bind} }}"));
    assert_eq!(
        only(&source("bind bogusField $half"), FIELD, "s.r"),
        "unknown field `bogusField` in `bind`; the binding to `T.half` is ignored"
    );
    let close = only(&source("bind opacty $half"), FIELD, "s.r");
    assert!(close.ends_with("did you mean `opacity`?"), "{close}");
}

#[test]
fn a_token_of_the_wrong_type_is_reported() {
    let rect = |attrs: &str, body: &str| {
        let screen = format!("rect \"R\" id=\"s.r\" h=10 {attrs} {{ {body} }}");
        only(&design("", &screen), TOKEN, "s.r")
    };
    assert_eq!(
        rect("w=$ink", ""),
        "token `T.ink` is Color, but `width` takes Float; the binding is ignored"
    );
    let alias = rect("w=$alias", "");
    assert!(alias.contains("`T.alias` is Color"), "{alias}");
    let visible = rect("w=10", "bind visible $half");
    assert!(visible.contains("`visible` takes Boolean"), "{visible}");
    let gap = r#"frame "F" id="s.f" w=50 h=50 layout=row gap=$label {}"#;
    let gap = only(&design("", gap), TOKEN, "s.f");
    assert!(gap.contains("is String, but `gap` takes Float"), "{gap}");
    let text = r#"text "x" id="s.t" size=14 fill=#000000 { bind text.content $half }"#;
    let text = only(&design("", text), TOKEN, "s.t");
    assert!(text.contains("`text.content` takes String"), "{text}");
}

#[test]
fn known_fields_that_are_not_drawn_are_no_mistake() {
    let screen = r#"text "x" id="s.t" size=14 {
      bind font_family $label
      bind font_style $label
      bind line_height $half
      bind letter_spacing $half
      bind paragraph_spacing $half
      bind paragraph_indent $half
      bind text.content $label
      bind visible $shown
      bind text.color $alias
    }"#;
    assert_eq!(reported(&design("", screen)), []);
}

#[test]
fn an_undrawn_gradient_interpolation_is_a_warning() {
    let source = |words: &str| {
        let fill = format!("fill linear(#ffffff 0, #000000 1) {words}");
        design("", &format!("rect \"R\" id=\"s.r\" w=10 h=10 {{ {fill} }}"))
    };
    let both = source("interpolation=oklch hue=longer");
    let message = only(&both, GRADIENT, "s.r");
    assert_eq!(
        message,
        "gradient `fills[0]`: `interpolation=oklch hue=longer` is kept for the .fig file but not drawn: the renderer mixes the stops as without it"
    );
    let (_dir, engine) = project(&both);
    let issues = checked(&engine);
    assert_eq!(issues[0].severity, LintSeverity::Warning);
    let no_hue = only(&source("interpolation=oklab hue=longer"), GRADIENT, "s.r");
    assert!(no_hue.ends_with("`oklab` has no hue"), "{no_hue}");
    only(&source("hue=longer"), GRADIENT, "s.r");
    assert_eq!(reported(&source("interpolation=default hue=shorter")), []);
    assert_eq!(reported(&source("")), []);
}

#[test]
fn glass_on_a_text_an_icon_or_a_line_is_a_warning() {
    let text = |body: &str| format!("text \"x\" id=\"s.t\" size=14 fill=#000000 {{ {body} }}");
    let source = design("", &text("glass depth=20"));
    assert_eq!(
        only(&source, GLASS, "s.t"),
        "`glass` is kept for the .fig file but not drawn on text; put it on a frame or shape behind the text instead"
    );
    let (_dir, engine) = project(&source);
    let issues = checked(&engine);
    assert_eq!(issues[0].severity, LintSeverity::Warning);
    assert!(issues[0].line.is_some());
    only(
        &design("", &text("glass depth=20\nglass frost=4")),
        GLASS,
        "s.t",
    );
    let icon = r#"icon "zap" id="s.i" size=20 color=#000000 { glass depth=20 }"#;
    let icon = only(&design("", icon), GLASS, "s.i");
    assert!(icon.contains("behind the icon"), "{icon}");
    let line = r#"line "L" id="s.l" w=20 h=0 stroke=#000000 { glass depth=20 }"#;
    let line = only(&design("", line), GLASS, "s.l");
    assert!(line.contains("behind the line"), "{line}");
    let styled = design("", r#"text "x" id="s.t" size=14 fill=#000000 effect=@ice"#);
    let styles = "styles { effect ice { glass depth=20 } }\n  artboard";
    only(&styled.replacen("artboard", styles, 1), GLASS, "s.t");
}

#[test]
fn glass_in_a_component_is_reported_once() {
    let chip = CHIP.replace("fill=#000000\n", "fill=#000000 { glass depth=20 }\n");
    let screen = r#"instance "chip" id="s.a" { override "chip.label" text="1" }
    instance "chip" id="s.b""#;
    only(&design(&chip, screen), GLASS, "chip.label");
    let hidden = r#"instance "chip" id="s.a" { override "chip.label" visible=false }"#;
    let internal = design("", hidden).replacen(
        "artboard",
        &format!("internal-components {{ {chip} }}\n  artboard"),
        1,
    );
    let (_dir, engine) = project(&internal);
    assert_eq!(checked(&engine).len(), 1);
    assert_eq!(drawn(&engine, false).len(), 1);
    assert_eq!(drawn(&engine, true), [], "the target does not show it");
}

/// The glass findings of an unedited import: `check`, a cold and a cached render, and `--direct`.
fn glass_of_import(source: &str) -> [usize; 4] {
    let (dir, engine) = project(source);
    let (built, _) = engine
        .compile_to_fig_reported(FILE, None, None)
        .expect("build");
    let dir = dir.path();
    std::fs::copy(dir.join(&built.path), dir.join("built.fig")).expect("copy");
    std::fs::remove_file(dir.join(FILE)).expect("old source");
    engine.import("built.fig", FILE).expect("import");
    let of_render = |is_direct| {
        let found = drawn(&engine, is_direct).into_iter();
        found.filter(|diag| diag.code == GLASS.0).count()
    };
    let lint = checked(&engine).into_iter();
    let lint = lint.filter(|issue| issue.rule == GLASS.1).count();
    [lint, of_render(false), of_render(false), of_render(true)]
}

#[test]
fn glass_of_an_unedited_import_is_judged_by_what_its_instances_show() {
    let hidden = CHIP.replace(
        "fill=#000000\n",
        "fill=#000000 visible=false { glass depth=20 }\n",
    );
    let shows = r#"instance "chip" id="s.c" { override "chip.label" visible=true }"#;
    assert_eq!(glass_of_import(&design(&hidden, shows)), [1; 4]);
    let keeps = r#"instance "chip" id="s.c""#;
    assert_eq!(glass_of_import(&design(&hidden, keeps)), [0; 4]);
}

#[test]
fn glass_on_a_text_that_a_token_hides_is_not_reported() {
    let source = |token: &str| {
        let label = format!("fill=#000000 {{ glass depth=20\n bind visible ${token} }}\n");
        let chip = CHIP.replace("fill=#000000\n", &label);
        let off = "bool shown = true\n    bool gone = false";
        let source = design("", "").replacen("bool shown = true", off, 1);
        source.replacen(
            "artboard",
            &format!("internal-components {{ {chip} }}\n  artboard"),
            1,
        )
    };
    for (token, count) in [("gone", 0), ("shown", 1)] {
        let (_dir, engine) = project(&source(token));
        assert_eq!(checked(&engine).len(), count, "{token}");
        assert_eq!(drawn(&engine, false).len(), count, "{token}");
        assert_eq!(drawn(&engine, true), [], "{token}");
        let [lint, cold, cached, direct] = glass_of_import(&source(token));
        assert_eq!(
            [lint, cold, cached, direct],
            [count, count, count, 0],
            "{token}"
        );
    }
}

#[test]
fn glass_that_is_drawn_or_hidden_is_not_reported() {
    for screen in [
        r#"frame "F" id="s.f" w=50 h=50 { glass depth=20 }"#,
        r#"rect "R" id="s.r" w=50 h=50 { glass depth=20 }"#,
        r#"text "x" id="s.t" size=14 fill=#000000 { glass depth=20 visible=false }"#,
        r#"text "x" id="s.t" size=14 fill=#000000 visible=false { glass depth=20 }"#,
        r#"frame "F" id="s.f" w=50 h=50 visible=false {
          text "x" id="s.t" size=14 fill=#000000 { glass depth=20 } }"#,
    ] {
        assert_eq!(reported(&design("", screen)), [], "{screen}");
    }
}

#[test]
fn authored_mistakes_fail_check_with_their_place() {
    let screen = r#"rect "R" id="s.r" w=$ink h=10 { bind bogusField $half }
    instance "chip" id="s.c" { override "nope" text="x" }"#;
    let (_dir, engine) = project(&design(CHIP, screen));
    let issues = checked(&engine);
    let mut rules: Vec<&str> = issues.iter().map(|issue| issue.rule.as_str()).collect();
    rules.sort_unstable();
    assert_eq!(rules, [TARGET.1, TOKEN.1, FIELD.1]);
    for issue in &issues {
        assert_eq!(issue.severity, LintSeverity::Error);
        assert!(issue.line.is_some(), "{issue:#?}");
    }
    let report = engine.check(FILE, ValidationMode::StrictAuthoring).unwrap();
    assert!(!report.passed);
    let strict = engine.check_strict(FILE, ValidationMode::StrictAuthoring);
    let error = strict.unwrap_err().to_string();
    assert!(
        error.contains("[unknown-bind-field] (s.r) unknown field"),
        "{error}"
    );
}

#[test]
fn imported_content_gives_one_warning_per_kind() {
    let mut screen = String::new();
    for at in 0..20 {
        screen.push_str(&format!(
            r#"rect "R" id="1:{at}" w=$ink h=10 {{ bind EFFECT_RADIUS $half
      fill linear(#ffffff 0, #000000 1) interpolation=oklch }}
    instance "chip" id="2:{at}" {{ override "9:9" text="x" }}
    "#
        ));
    }
    let found = reported(&design(CHIP, &screen));
    let codes: Vec<&str> = found.iter().map(|(code, ..)| code.as_str()).collect();
    assert_eq!(codes, [GRADIENT.0, TARGET.0, TOKEN.0, FIELD.0]);
    for (_, node, message) in &found {
        assert_eq!(*node, None);
        assert!(message.starts_with("20 imported "), "{message}");
    }
    let (_dir, engine) = project(&design(CHIP, &screen));
    let issues = checked(&engine);
    assert!(issues.iter().all(|i| i.severity == LintSeverity::Warning));
}

#[test]
fn imported_files_get_no_errors() {
    for name in [
        "kitchen_sink.fig",
        "openpencil_golden.fig",
        "mode_override_ref.fig",
    ] {
        let dir = TempDir::new().expect("tempdir");
        let fixture = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::copy(fixture, dir.path().join("in.fig")).expect("fixture");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        engine.import("in.fig", FILE).expect("import");
        let issues = checked(&engine);
        assert!(
            issues.len() <= ALL.len() && issues.iter().all(|i| i.severity == LintSeverity::Warning),
            "{name}: {issues:#?}"
        );
    }
}

/// A 40x40 component with `content`, shown at `size`.
fn resized(content: &str, size: &str) -> String {
    let component = format!("component \"I\" id=\"i\" x=300 w=40 h=40 {{ {content} }}");
    let instance = format!("instance \"x\" id=\"s.x\" component=\"i\" {size}");
    design(&component, &instance)
}

#[test]
fn a_boolean_that_stays_small_in_a_resized_instance_is_reported() {
    let ring = |attrs: &str, leaf: &str| {
        format!(
            "boolean \"Ring\" id=\"ring\" op=subtract fill=#000000 {attrs} {{ ellipse \"o\" id=\"o\" w=16 h=16 {leaf} }}"
        )
    };
    let full = ring("w=40 h=40", "");
    assert_eq!(
        only(&resized(&full, "w=80 h=80"), BOOLEAN, "ring"),
        "boolean `Ring` keeps its size while `x` is resized, so its shapes do not scale; add `constraints=[scale, scale]` to the boolean to scale it"
    );
    let wide = only(&resized(&full, "w=80 h=40"), BOOLEAN, "ring");
    assert!(wide.contains("keeps its width"), "{wide}");
    assert!(wide.contains("`constraints-h=scale`"), "{wide}");
    let grouped = format!("group \"G\" id=\"g\" w=40 h=40 {{ {full} }}");
    let grouped = only(&resized(&grouped, "w=80 h=80"), BOOLEAN, "ring");
    assert!(
        grouped.contains("every other layer of its group"),
        "{grouped}"
    );

    let small = "x=10 y=10 w=16 h=16";
    for stated in ["constraints=[stretch, stretch]", "constraints-h=stretch"] {
        let source = resized(&ring(small, stated), "w=80 h=80");
        let found = only(&source, BOOLEAN, "ring");
        assert!(
            found.contains("the constraints of `o` inside it"),
            "{found}"
        );
    }

    let quiet = [
        resized(&ring(small, ""), "w=80 h=80"),
        resized(&full, "w=40 h=40"),
        resized(
            &ring("w=40 h=40 constraints=[scale, scale]", ""),
            "w=80 h=80",
        ),
        resized(
            &ring("w=40 h=40 constraints=[stretch, stretch]", ""),
            "w=80 h=80",
        ),
        resized(
            &ring("w=40 h=40 constraints=[center, center]", ""),
            "w=80 h=80",
        ),
        resized(&ring(small, "constraints=[scale, scale]"), "w=80 h=80"),
        resized(&ring("w=40 h=40 visible=false", ""), "w=80 h=80"),
    ];
    for source in quiet {
        assert_eq!(reported(&source), [], "{source}");
    }
}

#[test]
fn a_text_that_cannot_scale_in_a_resized_boolean_is_reported() {
    let source = |attrs: &str| {
        let content = format!(
            "boolean \"Cut\" id=\"cut\" op=subtract w=40 h=40 fill=#000000 {attrs} {{ rect \"r\" id=\"r\" w=40 h=40\n text \"Hi\" id=\"t\" size=14 }}"
        );
        resized(&content, "w=80 h=80")
    };
    let found = only(&source("constraints=[scale, scale]"), BOOLEAN, "cut");
    assert!(
        found.contains("its text `t` keeps its font size"),
        "{found}"
    );
}

#[test]
fn a_turned_shape_that_would_be_skewed_in_a_boolean_is_reported() {
    let source = |turn: &str, size: &str| {
        let content = format!(
            "boolean \"Cut\" id=\"cut\" op=subtract w=40 h=40 fill=#000000 constraints=[scale, scale] {{ rect \"r\" id=\"r\" w=40 h=40\n rect \"t\" id=\"t\" x=10 y=15 w=20 h=10 rotation={turn} }}"
        );
        resized(&content, size)
    };
    let found = only(&source("30", "w=80 h=40"), BOOLEAN, "t");
    assert!(found.contains("`t` is turned in boolean `Cut`"), "{found}");
    for (turn, size) in [
        ("30", "w=80 h=80"),
        ("90", "w=80 h=40"),
        ("180", "w=80 h=40"),
    ] {
        assert_eq!(reported(&source(turn, size)), [], "{turn} {size}");
    }
}
