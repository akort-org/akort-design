#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;

use akort_design::prelude::*;

const DASHBOARD_SOURCE: &str = r#"
design "Inspector Sample" version=1 {
  tokens "Theme" modes=[dark, light] {
    color bg.surface = #111827 light=#ffffff
    color text.title = #f9fafb light=#111827
  }

  code-connect "header" source="src/ui/header.rs" component="AppHeader" label="GPUI"

  artboard "Overview" id="overview" w=640 h=240 fill=$bg.surface layout=column p=24 gap=12 {
    frame "Header" id="header" w=fill h=hug layout=row items=center gap=8 {
      icon "layers" id="header.icon" size=20 color=$text.title
      text "Overview" id="header.title" font="Inter" weight=600 size=20 color=$text.title
    }
    rect "Divider" id="divider" w=fill h=1 fill=#334155
  }
}
"#;

fn main() -> Result<(), Box<dyn Error>> {
    let parsed = parse_source(
        DASHBOARD_SOURCE,
        Some("overview.akdesign"),
        ParseMode::Strict,
    )?;
    let doc = &parsed.document;

    println!("Document: {} (v{})", doc.name, doc.version);
    println!(
        "Pages: {}, Nodes: {}, Collections: {}, Code Connect: {}",
        doc.pages.len(),
        doc.nodes.len(),
        doc.collections.len(),
        doc.code_connect.len()
    );

    for (id, node) in &doc.nodes {
        println!(
            "  node {} ({:?}) {:?} {}x{}",
            id, node.kind, node.name, node.width, node.height
        );
    }

    let formatted = AkDesignFormatter::new().format(doc);
    let reparsed = parse_source(&formatted, Some("formatted.akdesign"), ParseMode::Strict)?;
    println!(
        "Formatted and re-parsed {} nodes.",
        reparsed.document.nodes.len()
    );

    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("overview.akdesign"), &formatted)?;
    let engine = DesignEngine::new(dir.path())?;

    let light_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Theme".to_owned(), "light".to_owned())]),
        ..ThemeOverlay::default()
    };
    let resolved = engine.resolve_linked_view(doc, Some(&light_overlay), None)?;
    println!(
        "Resolved {} layout boxes under light mode.",
        resolved.layout.len()
    );
    Ok(())
}
