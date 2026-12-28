use std::path::Path;

use akort_design::engine::DesignEngine;
use akort_design::ir::{AssetStore, EffectKind, ParseMode, TEXT_LEVEL};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message,
    encode_message, import_fig, read_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter;
use tempfile::TempDir;

fn wire_effect_seed(fig: &[u8], node_name: &str) -> Option<KiwiValue> {
    let container = decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
    msg.field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .unwrap()
        .iter()
        .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some(node_name))
        .unwrap_or_else(|| panic!("missing wire node {node_name}"))
        .field("effects")
        .and_then(KiwiValue::as_array)
        .unwrap()[0]
        .field("seed")
        .cloned()
}

fn akdesign_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(akdesign_files(&path));
        } else if path.extension().and_then(|e| e.to_str()) == Some("akdesign") {
            out.push(path);
        }
    }
    out
}

fn roundtrip_via_engine(fig: &[u8], split: bool, strip_envelope: bool) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("in.fig"), fig).unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let (entry, envelope) = if split {
        engine.split_import("in.fig").unwrap();
        ("akdesign.toml", "preservation/fig-envelope.json")
    } else {
        engine.import("in.fig", "doc").unwrap();
        ("doc.akdesign", "doc.akdesign.fig-envelope.json")
    };
    if strip_envelope {
        std::fs::remove_file(dir.path().join(envelope)).unwrap();
        let line = format!("  preservation \"{envelope}\"\n");
        for path in akdesign_files(dir.path()) {
            let body = std::fs::read_to_string(&path).unwrap();
            if body.contains(&line) {
                std::fs::write(&path, body.replace(&line, "")).unwrap();
            }
        }
    }
    let art = engine.compile_to_fig(entry, None, None).unwrap();
    std::fs::read(dir.path().join(art.path)).unwrap()
}

#[test]
fn noise_and_texture_seed_roundtrips_single_and_split_with_and_without_envelope() {
    let src = r#"design "NoiseSeeds" version=1 {
  page "Page" id="page" {
    artboard "Board" id="board" x=0 y=0 w=400 h=200 {
      rect "mono-absent" id="ma" x=0 y=0 w=40 h=40 fill=#ffffff {
        noise mono size=2
      }
      rect "mono-zero" id="mz" x=40 y=0 w=40 h=40 fill=#ffffff {
        noise mono size=2 seed=0
      }
      rect "duo-2133" id="d2" x=80 y=0 w=40 h=40 fill=#ffffff {
        noise duo size=2 seed=2133
      }
      rect "multi-max" id="mm" x=120 y=0 w=40 h=40 fill=#ffffff {
        noise multi size=2 opacity=0.5 seed=4294967295
      }
      rect "tex-absent" id="ta" x=0 y=40 w=40 h=40 fill=#ffffff {
        texture size=4 radius=8
      }
      rect "tex-zero" id="tz" x=40 y=40 w=40 h=40 fill=#ffffff {
        texture size=4 radius=8 clip=false seed=0
      }
      rect "tex-2133" id="t2" x=80 y=40 w=40 h=40 fill=#ffffff {
        texture size=4 radius=8 seed=2133
      }
    }
  }
}
"#;
    let expected: [(&str, Option<KiwiValue>); 7] = [
        ("mono-absent", None),
        ("mono-zero", Some(KiwiValue::Uint(0))),
        ("duo-2133", Some(KiwiValue::Uint(2133))),
        ("multi-max", Some(KiwiValue::Uint(u32::MAX))),
        ("tex-absent", None),
        ("tex-zero", Some(KiwiValue::Uint(0))),
        ("tex-2133", Some(KiwiValue::Uint(2133))),
    ];

    let doc = parse_source(src, None, ParseMode::Strict).unwrap().document;
    let formatted = AkDesignFormatter::new().format(&doc);
    assert!(formatted.contains("noise mono size=2\n"), "{formatted}");
    assert!(
        formatted.contains("noise mono size=2 seed=0\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("noise duo size=2 seed=2133\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("noise multi size=2 opacity=0.5 seed=4294967295\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8 clip=false seed=0\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8 seed=2133\n"),
        "{formatted}"
    );

    let built_fig = compile_fig(&doc, &AssetStore::new(), None).unwrap();
    for (name, want) in &expected {
        assert_eq!(wire_effect_seed(&built_fig, name), *want, "direct {name}");
    }

    let (imported, assets) = import_fig(&built_fig).unwrap();
    let imported_text = AkDesignFormatter::new().format(&imported);
    assert!(
        !imported_text.contains("effect-exotic"),
        "seeded noise/texture must import in words, not effect-exotic:\n{imported_text}"
    );
    assert_eq!(imported_text, formatted);

    for (split, strip) in [(false, false), (false, true), (true, false), (true, true)] {
        let rebuilt = roundtrip_via_engine(&built_fig, split, strip);
        for (name, want) in &expected {
            assert_eq!(
                wire_effect_seed(&rebuilt, name),
                *want,
                "split={split} strip_envelope={strip} {name}"
            );
        }
    }

    const { assert!(TEXT_LEVEL >= 12) };
    let mut older_doc = parse_source(&imported_text, None, ParseMode::Strict)
        .unwrap()
        .document;
    older_doc.preserved = imported.preserved.clone();
    older_doc.preserved.as_mut().unwrap().text_level = 11;
    let duo_node = older_doc
        .nodes
        .values_mut()
        .find(|n| n.name == "duo-2133")
        .unwrap();
    let orig_wire = {
        let container =
            decode_fig_container(&read_zip_archive(&built_fig).unwrap()["canvas.fig"]).unwrap();
        let schema = decode_binary_schema(&container.schema_raw).unwrap();
        let msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
        let eff = msg
            .field("nodeChanges")
            .and_then(KiwiValue::as_array)
            .unwrap()
            .iter()
            .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some("duo-2133"))
            .unwrap()
            .field("effects")
            .and_then(KiwiValue::as_array)
            .unwrap()[0]
            .clone();
        encode_message(&schema, "Effect", &eff).unwrap()
    };
    duo_node.effects[0].kind = EffectKind::Exotic {
        kind: "NOISE".to_owned(),
        raw: akort_design::ir::UnknownEffectRaw::from_kiwi_bytes(orig_wire),
    };
    let rebuilt_older = compile_fig(&older_doc, &assets, None).unwrap();
    assert_eq!(
        wire_effect_seed(&rebuilt_older, "duo-2133"),
        Some(KiwiValue::Uint(2133))
    );
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color/oracle/from-figma-5/handmade-noise.fig"]
fn handmade_noise_fig_keeps_seed_2133_through_import_and_build() {
    let fig_path =
        Path::new("/tmp/figma-oracle/exact-color/oracle/from-figma-5/handmade-noise.fig");
    assert!(fig_path.exists(), "missing {}", fig_path.display());
    let orig_fig = std::fs::read(fig_path).unwrap();
    assert_eq!(
        wire_effect_seed(&orig_fig, "Rectangle 1"),
        Some(KiwiValue::Uint(2133))
    );

    for (split, strip) in [(false, false), (false, true), (true, false), (true, true)] {
        let built = roundtrip_via_engine(&orig_fig, split, strip);
        assert_eq!(
            wire_effect_seed(&built, "Rectangle 1"),
            Some(KiwiValue::Uint(2133)),
            "handmade-noise split={split} strip_envelope={strip}"
        );
    }
}
