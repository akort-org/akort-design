//! Token-only shorthands.

use super::*;

fn token_source(body: &str) -> String {
    format!(
        r##"design "Tokens" version=1 {{
  tokens "Theme" modes=[light] {{
    radius card = 14
    space pad.a = 18
    space pad.b = 40
    size dot = 36
    size big = 28
    color ink = #b91c1c
  }}
  artboard "Screen" id="screen" w=320 h=200 fill=#ffffff layout=column gap=8 p=8 {{
{body}
  }}
}}
"##
    )
}

fn boxed(attrs: &str) -> String {
    token_source(&format!(
        r##"    frame "Box" id="box" w=hug h=hug layout=row fill=#2563eb {attrs} {{
      rect "Inner" id="box.inner" w=30 h=20 fill=#facc15
    }}"##
    ))
}

/// Parity of one token shorthand; returns the re-imported node.
fn token_parity(source: &str, name: &str) -> NodeRecord {
    let ws = Workspace::single(source);
    let doc = ws.assert_parity("doc.akdesign", "screen", &[name]);
    node_named(&doc, name).clone()
}

fn padding_of(node: &NodeRecord) -> [f32; 4] {
    let p = node
        .auto_layout
        .as_ref()
        .unwrap_or_else(|| panic!("`{}` has no auto layout", node.name))
        .padding;
    [p.top, p.right, p.bottom, p.left]
}

#[test]
fn token_radius_shorthand_round_trips() {
    let node = token_parity(&boxed("radius=$card p=10"), "Box");
    let r = node.corner_radii;
    assert_eq!(
        [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
        [14.0; 4]
    );
    assert_binding(&node, "card");
}

#[test]
fn token_p_shorthand_round_trips() {
    let node = token_parity(&boxed("p=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [18.0; 4]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_px_shorthand_round_trips() {
    let node = token_parity(&boxed("px=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [0.0, 18.0, 0.0, 18.0]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_py_shorthand_round_trips() {
    let node = token_parity(&boxed("py=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [18.0, 0.0, 18.0, 0.0]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_p_with_pl_override_round_trips() {
    let node = token_parity(&boxed("p=$pad.a pl=$pad.b"), "Box");
    assert_eq!(padding_of(&node), [18.0, 18.0, 18.0, 40.0]);
    assert_binding(&node, "pad.a");
    assert_binding(&node, "pad.b");
}

#[test]
fn token_size_shorthand_on_shape_round_trips() {
    let source = token_source(r##"    rect "Dot" id="dot" size=$dot fill=#2563eb"##);
    let node = token_parity(&source, "Dot");
    assert_eq!((node.width, node.height), (36.0, 36.0));
    assert_binding(&node, "dot");
}

#[test]
fn token_size_shorthand_on_text_round_trips() {
    let source = token_source(r##"    text "Big" id="big" font="Inter" size=$big color=#111111"##);
    let node = token_parity(&source, "Big");
    let size = node.text.as_ref().expect("text").default_style.font_size;
    assert_eq!(size, 28.0);
    assert_binding(&node, "big");
}

#[test]
fn token_color_shorthand_on_text_round_trips() {
    let source = token_source(r##"    text "Inked" id="inked" font="Inter" size=24 color=$ink"##);
    let node = token_parity(&source, "Inked");
    assert_binding(&node, "ink");
}

#[test]
fn literal_instance_radius_beats_component_token_radius() {
    let source = r##"design "Radius" version=1 {
  tokens "Theme" modes=[light] {
    radius card = 24
  }
  component "Card" id="card" w=120 h=60 radius=$card fill=#2563eb {
    rect "Mark" id="card.mark" x=50 y=25 w=10 h=10 fill=#facc15
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=320 h=200 fill=#ffffff layout=column gap=8 p=8 {
      instance id="screen.sharp" name="Sharp" component="card" radius=2
      instance id="screen.round" name="Round" component="card"
    }
  }
}
"##;
    let ws = Workspace::single(source);
    let fig = ws.compile("doc.akdesign", "out.fig");
    let direct = ws.render("doc.akdesign", "screen", None);
    // Pixel (9, top+1) is outside a 24px corner but inside a 2px one.
    let pixel = |img: &RgbaImage, x: u32, y: u32| {
        let i = ((y * img.width + x) * 4) as usize;
        img.pixels[i..i + 4].to_vec()
    };
    assert_ne!(
        pixel(&direct, 9, 9),
        pixel(&direct, 9, 77),
        "direct render: literal radius=2 must win over radius=$card"
    );
    assert_same_pixels(&direct, &ws.render("out.fig", "screen", None));
    let doc = import_fig(&fig).expect("import").0;
    let r = node_named(&doc, "Sharp").corner_radii;
    assert_eq!(
        [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
        [2.0; 4],
        "imported literal of the overriding instance"
    );
}
