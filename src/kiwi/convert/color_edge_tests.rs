//! Loops of faded aliases, and shadows of older texts, with what an export reports of them.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, ColorRgba, Effect, NodeId, PaintKind,
    ParseMode, PreservedFigData, TEXT_LEVEL, ThemeOverlay, VariableValue,
};
use crate::lang::parse_source;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::variables::resolve::resolve_token_ref;

use super::{compile_fig_with_diagnostics, import_fig};

fn parse(source: &str) -> AkDesignDocument {
    let parsed = parse_source(source, None, ParseMode::Strict);
    parsed.expect("parse").document
}

fn build(doc: &AkDesignDocument, assets: &AssetStore) -> (Vec<u8>, Vec<CapabilityDiagnostic>) {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    compile_fig_with_diagnostics(doc, assets, None, &budget, &limits).expect("build")
}

/// The colour of the first paint of a layer while the collections have `modes`.
fn shown(doc: &AkDesignDocument, layer: &str, modes: &[(&str, &str)]) -> Option<ColorRgba> {
    let PaintKind::Solid { token_ref, .. } = &doc.nodes[&NodeId::new(layer)].fills[0].kind else {
        panic!("a plain paint");
    };
    let modes = modes
        .iter()
        .map(|(own, mode)| ((*own).to_owned(), (*mode).to_owned()));
    let overlay = ThemeOverlay {
        active_modes: modes.collect(),
        ..ThemeOverlay::default()
    };
    match resolve_token_ref(doc, token_ref.as_deref()?, Some(&overlay), None) {
        Ok(VariableValue::Color(color)) => Some(color),
        _ => None,
    }
}

const LOOP: &str = r##"design "Loop" version=1 {
  tokens "A" modes=[dark, light] default=dark {
    color ink = #ff0000 light=alias("B", "ink{50%}")
  }
  tokens "B" modes=[dark, light, green] default=dark {
    color ink = #0000ff light=alias("A", "ink") green=#00ff00
  }
  page "Home" id="home" {
    rect "A" id="a" w=10 h=10 { fill solid token="A/ink{50%}" }
    rect "B" id="b" w=10 h=10 { fill solid token="B/ink{25%}" }
    rect "C" id="c" w=10 h=10 { fill solid token="A/ink" }
  }
}
"##;

#[test]
fn a_loop_keeps_the_colour_of_every_pair_of_modes_that_has_one() {
    let authored = parse(LOOP);
    let (fig, found) = build(&authored, &AssetStore::new());
    let (doc, assets) = import_fig(&fig).expect("import");
    for a in ["dark", "light"] {
        for b in ["dark", "light", "green"] {
            for layer in ["a", "b", "c"] {
                let modes = [("A", a), ("B", b)];
                // In this pair the loop is real, so there is no colour to keep.
                if let Some(color) = shown(&authored, layer, &modes) {
                    let kept = shown(&doc, layer, &modes);
                    assert_eq!(kept, Some(color), "{layer} {modes:?}");
                }
            }
        }
    }
    assert!(!found.is_empty());
    for own in &found {
        assert_eq!(own.code, "ColorAlphaLoopNotExported", "{}", own.message);
        assert!(own.message.contains("`$B/ink/") || own.message.contains("`$A/ink/"));
        assert!(own.message.contains("mode `light`"), "{}", own.message);
        assert!(own.message.contains("collection `"), "{}", own.message);
    }
    let (again, _) = build(&doc, &assets);
    let (again, _) = import_fig(&again).expect("import again");
    assert_eq!(again.collections, doc.collections);
}

/// `count` variables in as many collections, each an alias of all others with an alpha of its own.
fn knot(count: usize) -> AkDesignDocument {
    let mut source = "design \"Knot\" version=1 {\n".to_owned();
    for own in 0..count {
        let modes: Vec<String> = (0..count).map(|mode| format!("m{mode}")).collect();
        source += &format!(
            "  tokens \"C{own}\" modes=[{}] {{\n    color ink = #ff0000",
            modes.join(", ")
        );
        for other in 1..count {
            let to = (own + other) % count;
            source += &format!(" m{other}=alias(\"C{to}\", \"ink{{5{own}.{other}%}}\")");
        }
        source += "\n  }\n";
    }
    source += "  page \"P\" id=\"p\" {\n    rect \"A\" id=\"a\" w=1 h=1 { fill solid token=\"C0/ink{50%}\" }\n  }\n}\n";
    parse(&source)
}

#[test]
fn a_knot_of_loops_stays_small() {
    let (fig, found) = build(&knot(7), &AssetStore::new());
    let (doc, _) = import_fig(&fig).expect("import");
    let made: usize = doc
        .collections
        .values()
        .map(|own| own.variables.len())
        .sum();
    assert!(made < 5000, "{made}");
    assert!(
        found
            .iter()
            .any(|own| own.code == "ColorAlphaLoopNotExported")
    );
}

const SHADOWS: &str = r##"design "Old" version=1 {
  tokens "T" modes=[light, dark] default=light {
    color first = #ff0000 dark=#0000ff
    color second = #ff0000 dark=#ffff00
  }
  page "Home" id="home" {
    rect "A" id="a" x=5 y=5 w=10 h=10 fill=#00ff00 {
SHADOWS
    }
  }
}
"##;

/// `lines` as a file, read back as the text of version 1.4.0, which has no variables on shadows.
fn older(lines: &[&str]) -> (AkDesignDocument, AssetStore) {
    let source = SHADOWS.replace("SHADOWS", &lines.join("\n"));
    let (fig, _) = build(&parse(&source), &AssetStore::new());
    let (mut doc, assets) = import_fig(&fig).expect("import");
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = 13;
    doc.preserved = Some(preserved.into());
    for effect in shadows(&mut doc) {
        effect.color_token = None;
    }
    (doc, assets)
}

fn shadows(doc: &mut AkDesignDocument) -> &mut Vec<Effect> {
    &mut doc.nodes.get_mut(&NodeId::new("a")).expect("layer").effects
}

fn recovered(doc: &AkDesignDocument, assets: &AssetStore) -> (Vec<Option<String>>, Vec<String>) {
    let (fig, found) = build(doc, assets);
    let (mut doc, _) = import_fig(&fig).expect("import");
    let tokens = shadows(&mut doc).iter().map(|own| own.color_token.clone());
    let codes = found.iter().map(|own| {
        assert_eq!(own.node_id.as_deref(), Some("a"), "{}", own.message);
        assert!(own.message.contains("`$T/"), "{}", own.message);
        own.code.clone()
    });
    (tokens.collect(), codes.collect())
}

const FIRST: &str = "shadow x=14 y=0 blur=0 color=$first";
const SECOND: &str = "shadow x=0 y=14 blur=0 color=$second";
const TWIN: &str = "shadow x=14 y=0 blur=0 color=$second";
const PLAIN: &str = "inner-shadow x=1 y=1 blur=2 color=#00ff00";

fn is_token(name: &str) -> Option<String> {
    Some(format!("T/{name}"))
}

#[test]
fn a_shadow_of_an_older_text_keeps_its_variable_wherever_it_stands() {
    let lines = [FIRST, PLAIN, SECOND];
    let (mut doc, assets) = older(&lines);
    let all = vec![is_token("first"), None, is_token("second")];
    assert_eq!(recovered(&doc, &assets), (all.clone(), vec![]));
    doc.nodes.get_mut(&NodeId::new("a")).expect("layer").opacity = 0.5;
    assert_eq!(recovered(&doc, &assets), (all, vec![]));
    shadows(&mut doc).reverse();
    let turned = vec![is_token("second"), None, is_token("first")];
    assert_eq!(recovered(&doc, &assets), (turned, vec![]));
    shadows(&mut doc).remove(0);
    let rest = vec![None, is_token("first")];
    assert_eq!(recovered(&doc, &assets), (rest, vec![]));
}

#[test]
fn a_changed_shadow_of_an_older_text_keeps_its_colour_and_is_reported() {
    let (doc, assets) = older(&[FIRST, SECOND]);
    let edits: [fn(&mut Effect); 3] = [
        |own| own.visible = false,
        |own| own.blend_mode = crate::ir::BlendMode::Multiply,
        |own| {
            if let crate::ir::EffectKind::DropShadow { spread, .. } = &mut own.kind {
                *spread = 3.0;
            }
        },
    ];
    for edit in edits {
        let mut doc = doc.clone();
        edit(&mut shadows(&mut doc)[0]);
        let (tokens, codes) = recovered(&doc, &assets);
        assert_eq!(tokens, [None, is_token("second")]);
        assert_eq!(codes, ["ShadowTokenNotRecovered"]);
    }
}

#[test]
fn equal_shadows_with_other_variables_are_not_guessed_after_a_move() {
    let (mut doc, assets) = older(&[FIRST, TWIN, SECOND]);
    let all = vec![is_token("first"), is_token("second"), is_token("second")];
    assert_eq!(recovered(&doc, &assets), (all.clone(), vec![]));
    doc.nodes.get_mut(&NodeId::new("a")).expect("layer").opacity = 0.5;
    assert_eq!(recovered(&doc, &assets), (all, vec![]));
    shadows(&mut doc).rotate_right(1);
    let (tokens, codes) = recovered(&doc, &assets);
    assert_eq!(tokens, [is_token("second"), None, None]);
    assert_eq!(codes, ["ShadowTokenNotRecovered"]);

    // Equal ones with one variable need no guess.
    let (mut doc, assets) = older(&[FIRST, FIRST, SECOND]);
    shadows(&mut doc).rotate_right(1);
    let all = vec![is_token("second"), is_token("first"), is_token("first")];
    assert_eq!(recovered(&doc, &assets), (all, vec![]));
}

#[test]
fn a_shared_style_of_an_older_text_keeps_the_variables_of_moved_shadows() {
    let source = SHADOWS.replace("SHADOWS", "").replace(
        "  page",
        &format!("  styles {{ effect \"Lift\" {{\n{FIRST}\n{SECOND}\n}} }}\n  page"),
    );
    let (fig, _) = build(&parse(&source), &AssetStore::new());
    let (mut doc, assets) = import_fig(&fig).expect("import");
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = TEXT_LEVEL - 1;
    doc.preserved = Some(preserved.into());
    let style = doc.styles.get_mut("Lift").expect("style");
    style.effects.reverse();
    for effect in &mut style.effects {
        effect.color_token = None;
    }
    let (fig, found) = build(&doc, &assets);
    assert_eq!(found, []);
    let (doc, _) = import_fig(&fig).expect("import again");
    let tokens: BTreeMap<usize, Option<String>> = doc.styles["Lift"]
        .effects
        .iter()
        .map(|own| own.color_token.clone())
        .enumerate()
        .collect();
    assert_eq!(
        tokens,
        [(0, is_token("second")), (1, is_token("first"))].into()
    );
}
