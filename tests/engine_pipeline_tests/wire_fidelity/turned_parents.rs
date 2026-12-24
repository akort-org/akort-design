//! Children keep their place in a parent that is turned or mirrored on the page.

use super::*;

/// Three levels down at stated places, with every kind of constraint.
fn nested(parent: &str) -> String {
    let constraints = ["min", "max", "center", "stretch", "scale"];
    let leaves = constraints.iter().enumerate().map(|(at, kind)| {
        format!(
            r##"rect "{kind}" id="{kind}" x={at}.3 y={at}1.1 w=20 h=10 fill=#ff0000 constraints-h={kind} constraints-v={kind}"##
        )
    });
    let leaves: Vec<_> = leaves.collect();
    format!(
        r##"group "outer" id="outer" x=87.10673 y=97.46478 w=66.00083 h=300.00012 {parent} constraints-h=scale constraints-v=scale {{
          rect "first" id="first" x=0 y=0 w=34 h=72 fill=#00ff00 constraints-h=scale constraints-v=scale
          group "inner" id="inner" x=5.5 y=80.25 w=60 h=90 rotation=33 {{
            {}
          }}
        }}"##,
        leaves.join("\n")
    )
}

#[test]
fn children_of_turned_and_mirrored_groups_stay_where_the_text_puts_them() {
    for parent in [
        "",
        "rotation=-16",
        "rotation=180",
        "flip-x=true",
        "rotation=200 flip-y=true",
    ] {
        let wire = stable(&nested(parent));
        let at = |name: &str| {
            let found = wire.transform(name);
            [found.m02, found.m12]
        };
        assert_eq!(at("first"), [0.0, 0.0], "{parent}");
        for (index, name) in ["min", "max", "center", "stretch", "scale"]
            .iter()
            .enumerate()
        {
            let stated = [index as f32 + 0.3, index as f32 * 10.0 + 1.1];
            let near = at(name)
                .iter()
                .zip(stated)
                .all(|(found, stated)| (found - stated).abs() < 1e-5);
            assert!(near, "{parent} {name}: {:?} for {stated:?}", at(name));
        }
    }
}

#[test]
fn a_turned_frame_places_the_children_that_its_layout_moves() {
    let wire = stable(
        r##"frame "row" id="row" x=200 y=100 w=300 h=80 rotation=90 layout=row gap=10 p=5 {
          rect "a" id="a" w=50 h=20 fill=#ff0000
          rect "b" id="b" w=50 h=20 fill=#00ff00
        }"##,
    );
    let at = |name: &str| {
        let found = wire.transform(name);
        [found.m02, found.m12].map(|v| (v * 100.0).round() / 100.0)
    };
    assert_eq!([at("a"), at("b")], [[5.0, 5.0], [65.0, 5.0]]);
}
