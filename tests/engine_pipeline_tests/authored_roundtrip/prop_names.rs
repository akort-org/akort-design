//! Overrides that call a component property by its plain name look the same from the source and from a `.fig`.

use super::*;

const COMPONENTS: &str = r##"
  component "Icon A" id="icon.a" w=16 h=16 fill=#ff0000 {}
  component "Icon B" id="icon.b" w=16 h=16 fill=#0000ff {}
  component "Badge" id="badge" w=80 h=24 fill=#ffffff {
    prop "label" type=text default="New"
    prop "shown" type=boolean default=true
    prop "icon" type=instance-swap default="icon.a"
    text "Badge Text" id="badge.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    rect "Badge Dot" id="badge.dot" x=60 w=10 h=10 fill=#00aa00 { prop-ref VISIBLE="shown" }
    instance "icon.a" id="badge.icon" x=40 { prop-ref OVERRIDDEN_SYMBOL_ID="icon" }
  }
  component "Chip" id="chip" w=80 h=24 fill=#ffeecc {
    prop "label" type=text default="Chip"
    text "Chip" id="chip.label" fill=#7f1d1d { prop-ref TEXT_DATA="label" }
  }
  component "Card" id="card" w=90 h=60 fill=#eeeeee {
    prop "label" type=text default="Card"
    text "Card" id="card.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    instance "badge" id="card.badge" y=30
  }
  component-set "Tag" id="tag" {
    prop "label" type=text default="Tag"
    component "Tone=A" id="tag.a" w=80 h=24 fill=#ffffff {
      text "Tag" id="tag.a.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    }
    component "Tone=B" id="tag.b" y=40 w=80 h=24 fill=#ffcccc {
      text "Tag" id="tag.b.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    }
  }
  component-set "Pill" id="pill" {
    component "Tone=A" id="pill.a" w=80 h=24 fill=#ffffff {
      prop "label" type=text default="Pill"
      text "Pill" id="pill.a.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    }
    component "Tone=B" id="pill.b" y=40 w=80 h=24 fill=#ccffcc {
      prop "label" type=text default="Pill"
      text "Pill" id="pill.b.label" fill=#111827 { prop-ref TEXT_DATA="label" }
    }
  }
  component "Loose" id="loose" w=80 h=24 fill=#ffffff {
    text "Loose" id="loose.label" fill=#111827 { prop-ref TEXT_DATA="nowhere" }
  }
"##;

fn source(instances: &str) -> String {
    format!(
        "design \"Props\" version=1 {{{COMPONENTS}\n  artboard \"Screen\" id=\"s\" x=300 w=120 h=140 fill=#ffffff {{\n{instances}\n  }}\n}}\n"
    )
}

fn workspace(instances: &str) -> Workspace {
    Workspace::single(&source(instances))
}

/// The override changes the picture, and does so in the same way after a compile and an import.
fn assert_applies(component: &str, overrides: &str) -> AkDesignDocument {
    let instance = |body: &str| format!("instance \"{component}\" id=\"i\" {{ {body} }}");
    let ws = workspace(&instance(overrides));
    let doc = ws.assert_parity("doc.akdesign", "s", &[]);
    let plain = workspace(&instance("")).render("doc.akdesign", "s", None);
    let direct = ws.render("doc.akdesign", "s", None);
    assert!(
        plain.pixels != direct.pixels,
        "`{overrides}` changes nothing in the direct render"
    );
    doc
}

#[test]
fn a_text_property_is_set_by_its_name() {
    let doc = assert_applies("badge", r#"override "@prop:label" text="WWWW""#);
    let instance = &doc.nodes[&NodeId::new("i")];
    let def = &doc.nodes[&NodeId::new("badge.label")].component_prop_refs["TEXT_DATA"];
    let targets = instance.instance_overrides.iter();
    let targets: Vec<_> = targets.map(|ov| ov.target_path.clone()).collect();
    assert_eq!(targets, [format!("@prop:{def}")]);
}

#[test]
fn a_boolean_property_is_set_by_its_name() {
    assert_applies("badge", r#"override "@prop:shown" visible=false"#);
}

#[test]
fn a_swap_property_is_set_by_its_name() {
    assert_applies("badge", r#"override "@prop:icon" component="icon.b""#);
}

#[test]
fn properties_of_a_nested_instance_are_set_by_name() {
    for value in [
        r#"label" text="WWWW""#,
        r#"shown" visible=false"#,
        r#"icon" component="icon.b""#,
    ] {
        assert_applies("card", &format!("override \"card.badge/@prop:{value}"));
    }
}

#[test]
fn components_with_the_same_property_name_do_not_mix() {
    let instances = r#"
    instance "badge" id="i1" { override "@prop:label" text="ONE" }
    instance "chip" id="i2" y=30 { override "@prop:label" text="TWO" }
    instance "card" id="i3" y=60 {
      override "@prop:label" text="OUTER"
      override "card.badge/@prop:label" text="INNER"
    }"#;
    workspace(instances).assert_parity("doc.akdesign", "s", &[]);
    assert_applies("card", r#"override "@prop:label" text="OUTER""#);
}

#[test]
fn a_property_of_a_component_set_reaches_its_variants() {
    for component in ["tag.a", "tag.b"] {
        assert_applies(component, r#"override "@prop:label" text="WWWW""#);
    }
}

#[test]
fn a_property_that_each_variant_defines_is_set_by_its_name() {
    for component in ["pill.a", "pill.b"] {
        assert_applies(component, r#"override "@prop:label" text="WWWW""#);
    }
}

#[test]
fn a_named_property_follows_a_swap() {
    for target in ["chip", "tag.b", "pill.b"] {
        let swap = format!("override \"card.badge\" component=\"{target}\"");
        let text = r#"override "card.badge/@prop:label" text="WWWW""#;
        let doc = assert_applies("card", &format!("{swap}\n{text}"));
        let swapped = workspace(&format!("instance \"card\" id=\"i\" {{ {swap} }}"));
        let ws = workspace(&format!("instance \"card\" id=\"i\" {{ {swap}\n{text} }}"));
        let [without, with] = [&swapped, &ws].map(|ws| ws.render("doc.akdesign", "s", None));
        assert!(without.pixels != with.pixels, "{target}");
        assert!(!doc.nodes[&NodeId::new("i")].instance_overrides.is_empty());
    }
}

#[test]
fn a_name_that_only_a_layer_uses_is_set_too() {
    assert_applies("loose", r#"override "@prop:nowhere" text="WWWW""#);
}

#[test]
fn a_property_named_by_its_id_keeps_working() {
    let badge = r##"design "Ids" version=1 {
  component "Badge" id="badge" w=80 h=24 fill=#ffffff {
    prop "label#1:5" type=text default="New"
    text "New" id="badge.label" fill=#111827 { prop-ref TEXT_DATA="1:5" }
  }
  artboard "Screen" id="s" y=100 w=100 h=100 fill=#ffffff {
    instance "badge" id="i" { override "@prop:1:5" text="WWWW" }
  }
}
"##;
    let doc = Workspace::single(badge).assert_parity("doc.akdesign", "s", &[]);
    let instance = &doc.nodes[&NodeId::new("i")];
    assert_eq!(instance.instance_overrides[0].target_path, "@prop:1:5");
}

#[test]
fn a_name_without_a_property_is_reported_by_the_compile() {
    let reported = |overrides: &str| {
        let ws = workspace(&format!("instance \"card\" id=\"i\" {{ {overrides} }}"));
        let engine = &ws.engine;
        let (_, found) = engine
            .compile_to_fig_reported("doc.akdesign", None, None)
            .expect("compile");
        let found = found
            .into_iter()
            .filter(|d| d.code == "OverridePropertyMissing");
        found.map(|d| (d.node_id, d.message)).collect::<Vec<_>>()
    };
    let known = r#"override "@prop:label" text="x"
      override "card.badge/@prop:shown" visible=false"#;
    assert_eq!(reported(known), []);
    // `shown` is a property of the badge, not of the card around it.
    for target in ["@prop:nope", "@prop:shown", "card.badge/@prop:nope"] {
        let found = reported(&format!("override \"{target}\" text=\"x\""));
        assert_eq!(found.len(), 1, "{target}: {found:?}");
        assert_eq!(found[0].0.as_deref(), Some("i"));
        assert!(found[0].1.contains(target), "{found:?}");
    }
}
