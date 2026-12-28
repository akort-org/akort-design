#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;

use akort_design::prelude::*;

const CARD_SOURCE: &str = r#"
design "Metric Card" version=1 {
  tokens "Theme" modes=[dark, light] {
    color bg.canvas  = #0f172a light=#f8fafc
    color bg.card    = #1e293b light=#ffffff
    color text.main  = #f8fafc light=#0f172a
    color accent.pri = #38bdf8 light=#0284c7
    radius card      = 12
  }

  artboard "Metric" id="metric-card" w=360 h=160 fill=$bg.canvas layout=column p=20 gap=12 {
    frame "Surface" id="surface" w=fill h=fill fill=$bg.card radius=$card layout=column p=16 gap=8 {
      frame "Header" id="header" w=fill h=hug layout=row items=center gap=8 {
        icon "activity" id="header.icon" size=18 color=$accent.pri
        text "Active Users" id="header.label" font="Inter" weight=600 size=14 color=$text.main
      }
      text "12,480" id="metric.value" font="JetBrains Mono" weight=600 size=28 color=$text.main
    }
  }
}
"#;

fn main() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("metric.akdesign"), CARD_SOURCE)?;

    let engine = DesignEngine::new(dir.path())?;

    let artifact = engine.compile_to_fig("metric.akdesign", None, None)?;
    println!(
        "Compiled .fig: {} bytes (sha256={})",
        artifact.bytes_len, artifact.sha256
    );

    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        scale: 2.0,
        ..RenderRequest::default()
    };
    let rendered = engine.render("metric.akdesign", Some("metric-card"), &req)?;
    let png_path = dir.path().join("metric-card.png");
    fs::write(&png_path, &rendered.output.png_bytes)?;
    println!(
        "Rendered PNG ({}x{}, backend={}): {} bytes -> {}",
        rendered.output.image.width,
        rendered.output.image.height,
        rendered.backend_used(),
        rendered.output.png_bytes.len(),
        png_path.display()
    );

    let svg = engine.export_svg("metric.akdesign", Some("metric-card"), None, None)?;
    let svg_path = dir.path().join("metric-card.svg");
    fs::write(&svg_path, svg.svg.as_bytes())?;
    println!(
        "Exported SVG: {} bytes -> {}",
        svg.svg.len(),
        svg_path.display()
    );

    if !rendered.output.diagnostics.is_empty() {
        println!("Diagnostics: {}", rendered.output.diagnostics.len());
    }
    Ok(())
}
