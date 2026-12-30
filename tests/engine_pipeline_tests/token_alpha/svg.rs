use akort_design::engine::DesignEngine;

use crate::token_alpha_fixtures::*;

/// The first tag after `data-node-id="<id>"` that starts with `<tag `.
fn tag<'a>(svg: &'a str, id: &str, tag: &str) -> &'a str {
    let start = svg
        .find(&format!("data-node-id=\"{id}\""))
        .unwrap_or_else(|| panic!("no {id}"));
    let rest = &svg[start..];
    let at = rest
        .find(&format!("<{tag} "))
        .unwrap_or_else(|| panic!("no <{tag}> in {id}"));
    &rest[at..at + rest[at..].find('>').expect("end of tag")]
}

fn has(text: &str, attrs: &[&str]) {
    for attr in attrs {
        assert!(text.contains(attr), "no `{attr}` in `{text}`");
    }
}

#[test]
fn svg_carries_the_colours_and_opacities_of_each_mode() {
    let dir = workspace(&[("p.akd", &paints()), ("g.akd", &gradients())]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for (mode, ink, brand) in [
        ("light", "#000000", "#c80000"),
        ("dark", "#c8c8c8", "#0000c8"),
    ] {
        let overlay = request(mode, Default::default()).overlay;
        let export = |file: &str| {
            let out = engine.export_svg(file, Some("root"), overlay.as_ref(), None);
            out.expect("svg").svg
        };
        let svg = export("p.akd");
        for (id, opacity) in [
            ("solid", "0.2"),
            ("both", "0.1"),
            ("soft", "0.25"),
            ("card.x", "0.1"),
        ] {
            let fill = format!("fill=\"{brand}\"");
            let alpha = format!("fill-opacity=\"{opacity}\"");
            has(tag(&svg, id, "rect"), &[&fill, &alpha]);
        }
        let stroke = format!("stroke=\"{ink}\"");
        has(
            tag(&svg, "stroke", "rect"),
            &[&stroke, "stroke-opacity=\"0.15\""],
        );
        for opacity in ["0.2", "0.5", "1"] {
            let flood = format!("flood-color=\"{ink}\" flood-opacity=\"{opacity}\"");
            assert!(svg.contains(&flood), "{mode}: no `{flood}`");
        }

        let svg = export("g.akd");
        let solid = format!("<stop offset=\"0\" stop-color=\"{brand}\"/>");
        let clear = format!("<stop offset=\"1\" stop-color=\"{brand}\" stop-opacity=\"0\"/>");
        has(&svg, &[&solid, &clear]);
        let other = if mode == "light" {
            "#0000c8"
        } else {
            "#c80000"
        };
        assert!(!svg.contains(other), "{mode}: {other}");
    }
}
