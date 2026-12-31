//! The contrast rule judges the text that is drawn, whatever `visible`, `opacity` and content are stored beside a token.

use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::ir::ThemeOverlay;
use akort_design::lint::RULE_WCAG_CONTRAST;
use tempfile::TempDir;

use crate::common::config_only;

const DARK: &str = "[mode Theme=dark]";

fn engine(token: &str, layers: &str) -> (TempDir, DesignEngine) {
    let source = format!(
        "design \"D\" version=1 {{\n  tokens \"Theme\" modes=[light, dark] default=light {{\n    {token}\n  }}\n  artboard \"Screen\" id=\"screen\" w=400 h=200 fill=#ffffff {{\n    {layers}\n  }}\n}}\n"
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("d.akd"), &source).expect("source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

/// The contrast messages of white-on-white layers; `mode` fixes the mode instead of judging both.
fn messages(token: &str, layers: &str, mode: Option<&str>) -> Vec<String> {
    let (_dir, engine) = engine(token, layers);
    let overlay = mode.map(|mode| ThemeOverlay {
        active_modes: [("Theme".to_owned(), mode.to_owned())].into(),
        ..ThemeOverlay::default()
    });
    let config = config_only(RULE_WCAG_CONTRAST);
    let report = engine.lint("d.akd", &config, overlay.as_ref(), None);
    let report = report.unwrap_or_else(|e| panic!("{e}\n{layers}"));
    report.issues.into_iter().map(|own| own.message).collect()
}

fn text(attrs: &str, body: &str) -> String {
    format!(
        "text \"Label\" id=\"label\" x=10 y=10 size=14 color=#eeeeee {attrs} {{\n      {body}\n    }}"
    )
}

/// Drawn in light only, then in dark only.
#[track_caller]
fn assert_follows_the_token(light_only: &str, dark_only: &str, layers: &str) {
    let found = messages(light_only, layers, None);
    assert_eq!(found.len(), 1, "{layers}: {found:?}");
    assert!(!found[0].contains("[mode"), "{layers}: {found:?}");
    let found = messages(light_only, layers, Some("dark"));
    assert!(found.is_empty(), "{layers}: {found:?}");

    let found = messages(dark_only, layers, None);
    assert_eq!(found.len(), 1, "{layers}: {found:?}");
    assert!(found[0].ends_with(DARK), "{layers}: {found:?}");
    let found = messages(dark_only, layers, Some("light"));
    assert!(found.is_empty(), "{layers}: {found:?}");
}

const LIGHT_ONLY: &str = "bool shown = true dark=false";
const DARK_ONLY: &str = "bool shown = false dark=true";

#[test]
fn a_bound_visibility_beats_the_stored_one() {
    for stored in ["visible=true", "visible=false"] {
        let layers = text(stored, "bind visible $shown");
        assert_follows_the_token(LIGHT_ONLY, DARK_ONLY, &layers);
    }
}

#[test]
fn check_fails_on_text_that_the_dark_mode_shows() {
    let (_dir, engine) = engine(DARK_ONLY, &text("visible=false", "bind visible $shown"));
    let error = engine.check_strict("d.akd", ValidationMode::StrictAuthoring);
    let error = error.expect_err("check").to_string();
    assert!(error.contains(DARK), "{error}");
}

#[test]
fn a_bound_ancestor_hides_and_shows_its_text() {
    for stored in ["visible=true", "visible=false", "opacity=0"] {
        let bind = match stored {
            "opacity=0" => "bind opacity $strength",
            _ => "bind visible $shown",
        };
        let layers = format!(
            "frame \"Panel\" id=\"panel\" x=0 y=0 w=300 h=100 {stored} {{\n {bind}\n {}\n }}",
            text("", "")
        );
        if stored == "opacity=0" {
            let [light, dark] = ["number strength = 1 dark=0", "number strength = 0 dark=1"];
            assert_follows_the_token(light, dark, &layers);
        } else {
            assert_follows_the_token(LIGHT_ONLY, DARK_ONLY, &layers);
        }
    }
}

#[test]
fn a_bound_opacity_beats_the_stored_one() {
    for stored in ["opacity=0", "opacity=1"] {
        let layers = text(stored, "bind opacity $strength");
        assert_follows_the_token(
            "number strength = 1 dark=0",
            "number strength = 0 dark=1",
            &layers,
        );
    }
}

#[test]
fn a_bound_content_beats_the_stored_one() {
    for stored in ["content=\"\"", "content=\"Stored\""] {
        let layers = text(stored, "bind text.content $words");
        assert_follows_the_token(
            "string words = \"Hello\" dark=\"\"",
            "string words = \"\" dark=\"Hello\"",
            &layers,
        );
    }
}

/// Dark text on white, which only a black layer over the page makes unreadable.
#[test]
fn a_bound_layer_and_mask_beside_the_text_count_as_drawn() {
    let dark_text = "text \"Label\" id=\"label\" x=10 y=10 size=14 color=#111111";
    for stored in ["visible=true", "visible=false"] {
        let panel = format!(
            "rect \"Panel\" id=\"panel\" x=0 y=0 w=300 h=100 fill=#000000 {stored} {{ bind visible $shown }}\n {dark_text}"
        );
        assert_follows_the_token(LIGHT_ONLY, DARK_ONLY, &panel);
        // A mask far away from the text hides it, so it counts only while the mask is off.
        let masked = format!(
            "rect \"Cut\" id=\"cut\" x=300 y=150 w=20 h=20 fill=#000000 mask=true {stored} {{ bind visible $shown }}\n {}",
            text("", "")
        );
        assert_follows_the_token(DARK_ONLY, LIGHT_ONLY, &masked);
    }
}

#[test]
fn nested_ancestors_with_outer_hidden_by_token_per_mode() {
    let layers = format!(
        "frame \"Outer\" id=\"outer\" x=0 y=0 w=300 h=120 visible=true {{\n      bind visible $shown\n      frame \"Inner\" id=\"inner\" x=10 y=10 w=280 h=100 visible=true {{\n        {}\n        text \"Second\" id=\"second\" x=10 y=40 size=14 color=#eeeeee\n      }}\n    }}",
        text("", "")
    );
    let found = messages(LIGHT_ONLY, &layers, None);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|m| !m.contains("[mode")), "{found:?}");
    assert!(messages(LIGHT_ONLY, &layers, Some("dark")).is_empty());

    let found = messages(DARK_ONLY, &layers, None);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|m| m.ends_with(DARK)), "{found:?}");
    assert!(messages(DARK_ONLY, &layers, Some("light")).is_empty());
}

#[test]
fn outside_stroke_bound_weight_reaches_over_text_in_other_mode() {
    let token = "number border = 0 dark=40";
    let layers = concat!(
        "text \"Label\" id=\"label\" x=100 y=20 size=14 color=#111111\n",
        "    rect \"Neighbour\" id=\"neighbour\" x=10 y=10 w=60 h=60 fill=#000000 {\n",
        "      stroke #000000 weight=0 align=outside\n",
        "      bind stroke_weight $border\n",
        "    }",
    );
    let found = messages(token, layers, None);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with(DARK), "{found:?}");
    assert!(messages(token, layers, Some("light")).is_empty());
    let dark = messages(token, layers, Some("dark"));
    assert_eq!(dark.len(), 1, "{dark:?}");
    assert!(!dark[0].contains("[mode"), "{dark:?}");
}
