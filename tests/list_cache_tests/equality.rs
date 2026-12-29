//! Cold-vs-warm equality: Off, the first store and a hit from a new engine must agree in every byte.

use akort_design::engine::RenderRequest;
use akort_design::ir::{
    BlurKernel, BlurLook, ColorRgba, FigmaRounding, ThemeOverlay, VariableValue, ViewportSpec,
};

use crate::common::{Tally, write_file};
use crate::designs::{FEATURES, features_workspace, split_workspace};

fn check_targets(label: &str, targets: &[&str]) {
    let (dir, _) = features_workspace();
    let mut tally = Tally::default();
    for target in targets {
        tally.case(
            target,
            dir.path(),
            FEATURES,
            Some(target),
            &RenderRequest::default(),
        );
    }
    tally.finish(label);
}

#[test]
fn equal_text_with_spans_decorations_and_emoji() {
    check_targets("text", &["text", "text.spans", "text.emoji"]);
}

#[test]
fn equal_images_png_jpeg_webp_tiled_filtered() {
    check_targets(
        "images",
        &[
            "images",
            "img.png",
            "img.jpg",
            "img.webp",
            "img.filtered",
            "img.crop",
        ],
    );
}

#[test]
fn equal_shadows_blurs_and_strokes_with_inverted_clips() {
    check_targets(
        "effects",
        &[
            "fx",
            "fx.drop",
            "fx.cut",
            "fx.inner",
            "fx.blur",
            "fx.progressive",
            "fx.outside",
            "fx.inside",
        ],
    );
}

#[test]
fn equal_glass_noise_and_texture() {
    check_targets(
        "grain",
        &[
            "grain",
            "grain.mono",
            "grain.duo",
            "grain.multi",
            "grain.texture",
            "grain.glass",
        ],
    );
}

#[test]
fn equal_clips_masks_and_booleans() {
    check_targets(
        "clips",
        &[
            "clips",
            "clip.frame",
            "mask.alpha",
            "mask.vector",
            "mask.luma",
            "bool.union",
            "bool.sub",
            "bool.and",
            "bool.xor",
        ],
    );
}

#[test]
fn equal_patterns_underlays_instances_page_and_nested() {
    check_targets(
        "patterns",
        &[
            "patterns",
            "pat.nested",
            "lens",
            "glasslens",
            "uses",
            "uses.one",
            "uses.one.dot",
        ],
    );
    let (dir, _) = features_workspace();
    let mut tally = Tally::default();
    tally.case(
        "page",
        dir.path(),
        FEATURES,
        None,
        &RenderRequest::default(),
    );
    tally.case(
        "page by id",
        dir.path(),
        FEATURES,
        Some("p.home"),
        &RenderRequest::default(),
    );
    tally.finish("page");
}

fn request_variants() -> Vec<(String, RenderRequest)> {
    let base = RenderRequest::default;
    let mut out = Vec::new();
    for scale in [0.5, 1.0, 1.5, 3.0] {
        out.push((format!("scale {scale}"), RenderRequest { scale, ..base() }));
    }
    for max_edge in [57, 4000] {
        out.push((
            format!("max_edge {max_edge}"),
            RenderRequest {
                scale: 2.0,
                max_edge: Some(max_edge),
                ..base()
            },
        ));
    }
    for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
        out.push((
            format!("rounding {rounding:?}"),
            RenderRequest {
                scale: 0.33,
                rounding,
                ..base()
            },
        ));
    }
    for kernel in [BlurKernel::Tent, BlurKernel::Gaussian] {
        for dither in [true, false] {
            out.push((
                format!("kernel {kernel:?} dither {dither}"),
                RenderRequest {
                    look: BlurLook { kernel, dither },
                    ..base()
                },
            ));
        }
    }
    out.push((
        "background".to_owned(),
        RenderRequest {
            background: Some(ColorRgba::new(0.2, 0.4, 0.6, 0.5)),
            ..base()
        },
    ));
    out
}

#[test]
fn equal_under_scales_max_edge_rounding_kernels_and_dither() {
    let (dir, _) = features_workspace();
    let mut tally = Tally::default();
    for (label, req) in request_variants() {
        for target in ["fx", "lens", "patterns"] {
            tally.case(
                &format!("{target} {label}"),
                dir.path(),
                FEATURES,
                Some(target),
                &req,
            );
        }
    }
    tally.finish("requests");
}

#[test]
fn equal_split_project_with_modes_tokens_theme_file_and_viewport() {
    let dir = split_workspace("");
    let mut tally = Tally::default();
    let mut dark = ThemeOverlay::default();
    dark.active_modes
        .insert("Palette".to_owned(), "dark".to_owned());
    let mut token = ThemeOverlay::default();
    token.token_overrides.insert(
        "Palette.accent".to_owned(),
        VariableValue::Color(ColorRgba::new(0.0, 0.8, 0.2, 1.0)),
    );
    let theme = ThemeOverlay {
        theme_file: Some("themes/red.akdesign".to_owned()),
        ..ThemeOverlay::default()
    };
    let viewport = ViewportSpec {
        name: None,
        width: 420,
        height: 300,
        scale: 1.0,
    };
    let base = RenderRequest::default;
    let requests = [
        ("plain", base()),
        (
            "mode",
            RenderRequest {
                overlay: Some(dark),
                ..base()
            },
        ),
        (
            "token",
            RenderRequest {
                overlay: Some(token),
                ..base()
            },
        ),
        (
            "theme file",
            RenderRequest {
                overlay: Some(theme),
                ..base()
            },
        ),
        (
            "viewport",
            RenderRequest {
                viewport: Some(viewport),
                ..base()
            },
        ),
    ];
    for (label, req) in &requests {
        for (name, target) in [
            ("page", None),
            ("nested", Some("hero.card")),
            ("instance", Some("hero.chip")),
        ] {
            tally.case(
                &format!("{name} {label}"),
                dir.path(),
                "pages/home.akdesign",
                target,
                req,
            );
        }
    }
    tally.case("manifest entry", dir.path(), "akdesign.toml", None, &base());
    tally.finish("split");
}

#[test]
fn equal_with_missing_ids_and_raised_limits() {
    let dir = split_workspace("\n[limits]\nmax_project_files = 100\n");
    write_file(
        dir.path(),
        "screens/extra.akdesign",
        b"design \"split\" version=1 {\n  artboard \"Extra\" id=\"extra\" x=600 y=0 w=80 h=40 fill=#ffffff {\n    rect \"No id\" x=4 y=4 w=20 h=20 fill=#000000\n  }\n}\n",
    );
    let page = "use \"components/chip.akdesign\" as chip\nuse \"screens/hero.akdesign\" as hero\nuse \"screens/extra.akdesign\" as extra\n\ndesign \"split\" version=1 {\n  page \"Home\" id=\"p.home\" {\n  }\n}\n";
    write_file(dir.path(), "pages/home.akdesign", page.as_bytes());
    let mut tally = Tally::default();
    tally.config.limits.max_project_files += 100;
    let result = tally.case(
        "missing ids + raised limits",
        dir.path(),
        "pages/home.akdesign",
        Some("extra"),
        &RenderRequest::default(),
    );
    if let Some(result) = result {
        for code in ["IdMissing", "ManifestLimitsRaised"] {
            if !result.output.diagnostics.iter().any(|d| d.code == code) {
                tally.fail(format!("the case is not exercised: no {code}"));
            }
        }
    }
    tally.finish("diagnostics");
}

#[test]
fn equal_with_more_diagnostics_than_the_sidecar_keeps_one_by_one() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let mut source = String::from(
        "design \"many\" version=1 {\n  artboard \"Small\" id=\"small\" w=60 h=40 fill=#ffffff\n  artboard \"Many\" id=\"many\" x=100 w=60 h=40 {\n",
    );
    let long = "n".repeat(120);
    for i in 0..4500 {
        source.push_str(&format!(
            "    text \"a\" id=\"t{i}{long}\" x=0 y=0 w=10 h=12 size=8 fill=#000000 hanging-punctuation=true\n"
        ));
    }
    source.push_str("  }\n}\n");
    write_file(dir.path(), "many.akdesign", source.as_bytes());
    let mut tally = Tally::default();
    let result = tally.case(
        "grouped diagnostics",
        dir.path(),
        "many.akdesign",
        Some("small"),
        &RenderRequest::default(),
    );
    if let Some(result) = result
        && !result
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "CompileDiagnosticsGrouped")
    {
        tally.fail(format!(
            "the case is not exercised: {} diagnostics, none grouped",
            result.output.diagnostics.len()
        ));
    }
    tally.finish("grouped");
}
