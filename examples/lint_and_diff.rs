#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;

use akort_design::prelude::*;

const V1_SOURCE: &str = r#"
design "Checkout Banner" version=1 {
  artboard "Banner" id="banner" w=320 h=120 fill=#ffffff {
    frame "Frame 1" id="placeholder" x=12 y=12 w=60 h=30
    rect "Button" id="cta" x=16 y=56 w=120 h=40 fill=#2563eb
    text "Pay" id="cta.label" x=52 y=66 font="Inter" weight=600 size=14 color=#ffffff
  }
}
"#;

const V2_SOURCE: &str = r#"
design "Checkout Banner" version=1 {
  artboard "Banner" id="banner" w=320 h=120 fill=#ffffff {
    rect "Button" id="cta" x=16 y=40 w=140 h=44 fill=#16a34a
    text "Complete Order" id="cta.label" x=32 y=52 font="Inter" weight=600 size=14 color=#ffffff
  }
}
"#;

fn main() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("v1.akdesign"), V1_SOURCE)?;
    fs::write(dir.path().join("v2.akdesign"), V2_SOURCE)?;

    let engine = DesignEngine::new(dir.path())?;

    let lint = engine.lint(
        "v1.akdesign",
        &LintConfig::for_preset(LintPreset::All),
        None,
        None,
    )?;
    println!(
        "Lint v1: {} errors, {} warnings, {} info",
        lint.error_count, lint.warning_count, lint.info_count
    );
    for issue in &lint.issues {
        println!(
            "  [{:?}] {} ({}): {}",
            issue.severity,
            issue.rule,
            issue.node_id.as_deref().unwrap_or("-"),
            issue.message
        );
    }

    let diff = engine.diff(
        "v1.akdesign",
        "v2.akdesign",
        Some("banner"),
        true,
        DiffOptions::default(),
    )?;
    println!("\n{}", format_diff_markdown(&diff.semantic));
    if let Some(visual) = &diff.visual {
        println!(
            "Visual diff (CPU): {} / {} pixels changed ({:.2}%)",
            visual.changed_pixels, visual.total_pixels, visual.diff_pct
        );
    }
    Ok(())
}
