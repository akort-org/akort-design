use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

/// Both `check` and `render` fail; returns the two messages.
fn both_fail(files: &[(&str, &str)], theme: Option<&str>) -> [String; 2] {
    let dir = workspace(files);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let check = engine.check("main.akd", ValidationMode::StrictAuthoring);
    let mut req = request("light", Cpu);
    if let Some(theme) = theme {
        req.overlay.as_mut().expect("overlay").theme_file = Some(theme.to_owned());
    }
    let render = engine.render("main.akd", Some("root"), &req);
    let render = render.expect_err("render must fail").to_string();
    let check = match theme {
        Some(_) => render.clone(),
        None => check.expect_err("check must fail").to_string(),
    };
    [check, render]
}

fn main_source(node: &str) -> String {
    format!(
        r##"design "E" version=1 {{
  tokens "Theme" modes=[light, dark] default=light {{
    color brand = #c80000
    space gutter = 8
    radius card = 4
  }}
  artboard "root" id="root" w=40 h=40 {{
    rect "r" id="r" w=20 h=20 {node}
  }}
}}
"##
    )
}

fn says(messages: [String; 2], node: &str, expected: &[&str]) {
    for message in messages {
        assert!(
            !message.contains(['{', '}']),
            "{node}: braces in `{message}`"
        );
        for part in expected {
            assert!(message.contains(part), "{node}: no `{part}` in `{message}`");
        }
    }
}

#[test]
fn a_bad_reference_fails_check_and_render_with_the_authored_form() {
    for (node, expected) in [
        ("fill=$brand/150%", &["`$brand/150%`", "above 100%"][..]),
        ("fill=$brand/2", &["`$brand/2`", "`2%`"]),
        ("fill=$brand/-10%", &["`$brand/-10%`", "negative"]),
        ("fill=$brand/foo", &["`$brand/foo`", "not a number"]),
        ("fill=$nope/20%", &["$nope/20%"]),
        ("fill=$gutter/20%", &["`$gutter/20%`", "colour"]),
        (
            "fill=#000000 p=$gutter/50%",
            &["$gutter/50%", "only on colours"],
        ),
        (
            "fill=#000000 radius=$card/50%",
            &["$card/50%", "only on colours"],
        ),
    ] {
        let source = main_source(node);
        says(both_fail(&[("main.akd", &source)], None), node, expected);
    }
}

const MODULE: &str = "design \"T\" version=1 {\n  tokens \"Theme\" modes=[light, dark] default=light {\n    color brand = #c80000\n    space gutter = 8\n  }\n}\n";

const USER: &str = "design \"E\" version=1 {\n  use \"tokens/base.akd\" as t\n  artboard \"root\" id=\"root\" w=40 h=40 {\n    rect \"r\" id=\"r\" w=20 h=20 fill=FILL\n  }\n}\n";

#[test]
fn a_number_token_of_another_module_cannot_be_faded() {
    let user = USER.replace("FILL", "$t.gutter/20%");
    let files = [("main.akd", user.as_str()), ("tokens/base.akd", MODULE)];
    says(
        both_fail(&files, None),
        "module",
        &["`$t.gutter/20%`", "colour"],
    );
}

#[test]
fn a_theme_override_cannot_fade_a_number_token() {
    let user = USER.replace("FILL", "$t.brand");
    let theme = "use \"../tokens/base.akd\" as t\ntheme-override dark base=\"Theme\" {\n  color brand = $gutter/50%\n}\n";
    let files = [
        ("main.akd", user.as_str()),
        ("tokens/base.akd", MODULE),
        ("themes/x.akd", theme),
    ];
    let dir = workspace(&files);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut req = request("dark", Cpu);
    req.overlay.as_mut().expect("overlay").theme_file = Some("themes/x.akd".to_owned());
    let error = engine.render("main.akd", Some("root"), &req);
    let error = error.expect_err("render must fail").to_string();
    says(
        [error.clone(), error],
        "theme-override",
        &["`$Theme.gutter/50%`", "colour"],
    );
}
