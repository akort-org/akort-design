//! Shadows whose colour is a variable, and files that must not change.
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, EffectKind, NodeId, PreservedFigData, TEXT_LEVEL,
};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use sha2::{Digest, Sha256};

use crate::opacity_tokens::{SOURCE as OPACITY, named, parse};
use crate::override_keys::wire_nodes;

const SOURCE: &str = r##"design "Plain" version=1 {
  tokens "T" modes=[day, night] default=day {
    color brand = #336699 night=#99ccff80
    color link = $brand
  }
  page "Home" id="home" bg=#102030 {
    artboard "S" id="s" w=100 h=100 fill=$brand {
      rect "R" id="r" w=20 h=20 fill=$link {
        shadow x=0 y=2 blur=4 spread=0 color=#00000040
        inner-shadow x=0 y=1 blur=2 spread=0 color=#ff000080
      }
      text "Hello" id="l" x=30 fill=$brand
    }
  }
}
"##;

fn build(doc: &AkDesignDocument) -> Vec<u8> {
    compile_fig(doc, &AssetStore::new(), None).expect("build")
}

fn effects(doc: &mut AkDesignDocument) -> &mut Vec<akort_design::ir::Effect> {
    &mut doc.nodes.get_mut(&NodeId::new("r")).expect("layer").effects
}

fn paint_shadow(doc: &mut AkDesignDocument, at: usize, own: ColorRgba, token: Option<&str>) {
    let effect = &mut effects(doc)[at];
    effect.color_token = token.map(str::to_owned);
    if let EffectKind::DropShadow { color, .. } | EffectKind::InnerShadow { color, .. } =
        &mut effect.kind
    {
        *color = own;
    }
}

/// A plain and a faded variable on a layer, and a faded one in a shared style.
fn bound() -> AkDesignDocument {
    let mut doc = parse(&SOURCE.replace(
        "  page \"Home\"",
        "  styles { effect \"Lift\" { shadow x=0 y=2 blur=4 spread=0 color=#33669980 } }\n  page \"Home\"",
    ));
    let brand = ColorRgba::from_hex("#336699").expect("hex");
    paint_shadow(&mut doc, 0, brand, Some("T/brand"));
    let faded = ColorRgba { a: 0.2, ..brand };
    paint_shadow(&mut doc, 1, faded, Some("T/link{20%}"));
    let style = doc.styles.get_mut("Lift").expect("style");
    style.effects[0].color_token = Some("T/brand{50%}".to_owned());
    doc
}

fn shadow_vars(fig: &[u8], layer: &str) -> Vec<Option<KiwiValue>> {
    let nodes = wire_nodes(fig);
    let list = named(&nodes, layer).field("effects").expect("effects");
    let list = list.as_array().expect("a list").iter();
    let guid = |own: &KiwiValue| {
        let value = own.field("colorVar")?.field("value")?;
        value.field("alias")?.field("guid").cloned()
    };
    list.map(guid).collect()
}

#[test]
fn shadows_are_bound_and_come_back() {
    let fig = build(&bound());
    let nodes = wire_nodes(&fig);
    let guid = |name: &str| named(&nodes, name).field("guid").cloned();
    let own = [guid("brand"), guid("link-alpha-20")];
    assert_eq!(shadow_vars(&fig, "R"), own);
    assert_eq!(shadow_vars(&fig, "Lift"), [guid("brand-alpha-50")]);

    let (mut doc, assets) = import_fig(&fig).expect("import");
    assert_eq!(*effects(&mut doc), *effects(&mut bound()));
    assert_eq!(doc.styles["Lift"].effects, bound().styles["Lift"].effects);
    let second = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&second), wire_nodes(&fig));
    // An edit of the layer writes its record anew.
    let layer = doc.nodes.get_mut(&NodeId::new("r")).expect("layer");
    layer.opacity = 0.5;
    let edited = compile_fig(&doc, &assets, None).expect("build the edit");
    assert_eq!(shadow_vars(&edited, "R"), own);
}

fn at_level(doc: &mut AkDesignDocument, level: u32) {
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = level;
    doc.preserved = Some(preserved.into());
}

#[test]
fn a_literal_keeps_the_variable_only_in_an_older_text_with_the_same_colour() {
    let brand = ColorRgba::from_hex("#336699").expect("hex");
    // No file that version 1.4.0 has read holds a generated variable.
    let mut source = parse(SOURCE);
    paint_shadow(&mut source, 0, brand, Some("T/brand"));
    let fig = build(&source);
    let red = ColorRgba::from_hex("#ff0000").expect("hex");
    for (level, color, is_kept) in [
        (13, brand, true),
        (13, red, false),
        (TEXT_LEVEL, brand, false),
    ] {
        let (mut doc, assets) = import_fig(&fig).expect("import");
        paint_shadow(&mut doc, 0, color, None);
        at_level(&mut doc, level);
        let again = compile_fig(&doc, &assets, None).expect("build again");
        let found = shadow_vars(&again, "R");
        assert_eq!(found[0].is_some(), is_kept, "level {level} {color:?}");
        if is_kept {
            assert_eq!(wire_nodes(&again), wire_nodes(&fig));
        }
        let (mut seen, _) = import_fig(&again).expect("import again");
        let EffectKind::DropShadow { color: shown, .. } = effects(&mut seen)[0].kind else {
            panic!("a drop shadow");
        };
        assert_eq!(shown, color, "level {level}");
    }
}

#[test]
fn documents_without_the_feature_give_the_files_of_version_1_4_0() {
    let hash = |fig: &[u8]| -> String {
        let digest = Sha256::digest(fig);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let own = [
        (
            OPACITY,
            "5be78395d3b8a4835edd0cefab321237a27fb3f09d452446143674710a6eac13",
        ),
        (
            SOURCE,
            "d6263c792e7a25cacaa093315730eb83a4a1016017795be585b18e1ebc01431b",
        ),
    ];
    for (source, expected) in own {
        assert_eq!(hash(&build(&parse(source))), expected);
    }
    for (file, unedited, edited) in [
        (
            "kitchen_sink.fig",
            "0ddb4b059515f0c4b67907c6e6f1c2ea55de7f84d56b43264bb77f352eb6df45",
            "af723e4db7e40e32b6d9db7c0f567ab04d1648ae116c43a9f1daa36d5678081d",
        ),
        (
            "mode_override_ref.fig",
            "b222e440630c1c5d450846ac203d900a8e1343e5ada871db849de0f8dff2825a",
            "bac253b111e42c1e713f5b5ff0e651df13c4b873e6eb566ce4475d9ca2511f48",
        ),
        (
            "openpencil_golden.fig",
            "dce570201f70a62e624f76150f43d72b3b262840beb9b13e151e7e48c9f9ca27",
            "961173be32a5bbcb5754b762b5955df23fd5914413dbf705df4e066b05105be2",
        ),
        (
            "first_version_project/source.fig",
            "c401c3dc86dee11274d60a39f1259a9b1e44f0436c793dc65d3ad56e22e49996",
            "5fedaeae11503d2321f55b3a82013b17c9ede45ae47f29c3338f64287a87a97e",
        ),
    ] {
        let fig = std::fs::read(format!("tests/fixtures/{file}")).expect("fixture");
        let (mut doc, assets) = import_fig(&fig).expect("import");
        let built = |doc: &AkDesignDocument| hash(&compile_fig(doc, &assets, None).expect("build"));
        assert_eq!(built(&doc), unedited, "{file}");
        for node in doc.nodes.values_mut() {
            node.opacity = 0.5;
        }
        for style in doc.styles.values_mut() {
            style.name.push('x');
        }
        assert_eq!(built(&doc), edited, "{file}");
    }
}
