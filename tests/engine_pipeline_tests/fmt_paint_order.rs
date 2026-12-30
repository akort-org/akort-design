use std::path::Path;

use akort_design::engine::DesignEngine;
use akort_design::fs::JailedFs;
use akort_design::ir::ParseMode;
use akort_design::lang::AkDesignParser;
use akort_design::linker::{link_project, load_project_graph};
use akort_design::scene::expand_scene;
use tempfile::TempDir;

use crate::common::write_workspace_file;

/// What is drawn on the first page, from below to above.
fn painted(root: &Path, file: &str) -> Vec<String> {
    let fs = JailedFs::new(root).unwrap();
    let parser = AkDesignParser::new();
    let graph = load_project_graph(&fs, &parser, file, ParseMode::LosslessImport).unwrap();
    let doc = link_project(graph).unwrap().document;
    let shown = expand_scene(&doc, &doc.pages[0].id).unwrap();
    let mut order = Vec::new();
    let mut open: Vec<_> = shown
        .values()
        .filter(|own| own.parent.is_none())
        .map(|own| own.occurrence_id.clone())
        .collect();
    while let Some(id) = open.pop() {
        order.push(shown[&id].source_node_id.to_string());
        open.extend(shown[&id].children.iter().rev().cloned());
    }
    assert!(
        order.iter().any(|id| id == "i" || id.starts_with("i@")),
        "{order:?}"
    );
    order
}

/// Formats a card with `component` and `instance` in their bodies, which must not change what is drawn.
fn check(component: &str, instance: &str) -> String {
    check_beside("", component, instance)
}

fn check_beside(other: &str, component: &str, instance: &str) -> String {
    let source = format!(
        "design \"Card\" version=1 {{\n  {other}\n  component \"C\" id=\"c\" w=30 h=30 {{\n{component}\n  }}\n  artboard \"A\" id=\"board\" w=30 h=30 {{\n    instance \"I\" id=\"i\" component=\"c\" {{\n{instance}\n    }}\n  }}\n}}\n"
    );
    let dir = TempDir::new().unwrap();
    write_workspace_file(dir.path(), "card.akd", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).unwrap();
    let before = painted(dir.path(), "card.akd");
    engine
        .fmt("card.akd", false, true)
        .unwrap_or_else(|err| panic!("{err}\n{source}"));
    let text = std::fs::read_to_string(dir.path().join("card.akd")).unwrap();
    assert_eq!(painted(dir.path(), "card.akd"), before, "{source}\n{text}");
    let again = engine.fmt("card.akd", false, false).unwrap();
    assert_eq!(again.formatted_files["card.akd"], text);
    text
}

const LOOSE: &str = "rect \"Red\" id=\"red\" slot=\"body\" w=20 h=20 fill=#f00";
const BLOCK: &str = "slot \"body\" { rect \"Blue\" id=\"blue\" x=10 y=10 w=20 h=20 fill=#00f }";
const FREE: &str = "rect \"Free\" id=\"free\" w=5 h=5";

#[test]
fn fmt_keeps_loose_slot_children_where_they_are_drawn() {
    let slot = "slot \"body\"";
    check(slot, &format!("{LOOSE}\n{BLOCK}"));
    check(slot, &format!("{LOOSE}\n{FREE}\n{BLOCK}"));
    let joined = check(slot, &format!("{BLOCK}\n{FREE}\n{LOOSE}"));
    assert_eq!(joined.matches("slot \"body\" {").count(), 1, "{joined}");
    check(slot, &format!("{FREE}\n{LOOSE}"));
    check(slot, &format!("slot \"body\"\n{LOOSE}"));
}

#[test]
fn fmt_keeps_empty_slots_of_a_component_where_they_are_drawn() {
    let loose = "rect \"A\" id=\"a\" slot=\"x\" w=9 h=9";
    let fill = BLOCK;
    check(&format!("{loose}\nslot \"body\"\n{FREE}"), fill);
    check(&format!("{FREE}\nslot \"body\"\n{loose}"), fill);
    check(&format!("slot \"body\"\nslot \"x\" {{ {FREE} }}"), fill);
}

#[test]
fn fmt_keeps_children_that_no_slot_takes_where_they_are_drawn() {
    // `q` belongs to the nested instance, so `red` is drawn with the children that have no slot.
    let other = "component \"N\" id=\"n\" w=9 h=9 { slot \"q\" }";
    let nested =
        "instance \"J\" id=\"j\" component=\"n\" { rect \"Q\" id=\"qq\" slot=\"q\" w=1 h=1 }";
    let red = LOOSE.replace("body", "q");
    check_beside(other, nested, &format!("{FREE}\n{red}"));
    check_beside(other, nested, &format!("{red}\n{FREE}"));
}

/// Two screens that use the same ids, so the linked document has other names for them.
#[test]
fn fmt_keeps_the_drawing_order_of_ids_that_two_files_share() {
    let plain = "component \"C\" id=\"c\" w=30 h=30 { slot \"body\" }";
    // As above, `q` belongs to the nested instance.
    let nested = "component \"N\" id=\"n\" w=9 h=9 { slot \"q\" }\ncomponent \"C\" id=\"c\" w=30 h=30 {\n  instance \"J\" id=\"j\" component=\"n\" { rect \"Q\" id=\"qq\" slot=\"q\" w=1 h=1 }\n}";
    let red = LOOSE.replace("body", "q");
    for (library, body) in [
        (plain, format!("{LOOSE}\n{FREE}\n{BLOCK}")),
        (plain, format!("{BLOCK}\n{FREE}\n{LOOSE}")),
        (nested, format!("{FREE}\n{red}")),
        (nested, format!("{red}\n{FREE}")),
    ] {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, text: &str| write_workspace_file(dir.path(), rel, text.as_bytes());
        write("akdesign.toml", "name = \"Shared\"\n");
        write("components/c.akd", &format!("{library}\n"));
        for name in ["a", "b"] {
            let text = format!(
                "use \"components/c.akd\" as lib\nartboard \"{name}\" id=\"board-{name}\" w=30 h=30 {{\n  instance \"I\" id=\"i\" component=\"lib.c\" {{\n{body}\n  }}\n}}\n"
            );
            write(&format!("screens/{name}.akd"), &text);
        }
        let before = painted(dir.path(), "akdesign.toml");
        let engine = DesignEngine::new(dir.path()).unwrap();
        engine.fmt("akdesign.toml", false, true).unwrap();
        assert_eq!(painted(dir.path(), "akdesign.toml"), before, "{body}");
    }
}
