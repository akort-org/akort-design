//! Faded tokens, shadow tokens and page tokens through baselines, a split import and a sync back.

use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, NodeId, NodeKind, OverrideValue, PageMeta, Paint, PaintKind,
    SplitProject, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::split_io::{compute_baseline_digests, split_import, sync_back};

use crate::common::{MockFormatter, make_node, plan_to_split_project};
use crate::shadow_document::shadow_document;

fn solid(token: &str) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: Default::default(),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    }
}

fn collection(name: &str, variable: &str, value: VariableValue) -> VariableCollection {
    let variable_def = VariableDef {
        name: variable.to_owned(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([("default".to_owned(), value)]),
        description: None,
        semantic: None,
        usage: None,
    };
    VariableCollection {
        name: name.to_owned(),
        default_mode: "default".to_owned(),
        modes: vec![VariableMode {
            id: "default".to_owned(),
            name: "default".to_owned(),
        }],
        variables: BTreeMap::from([(variable.to_owned(), variable_def)]),
    }
}

/// A screen whose fill, stroke override, shadow and page use `theme.brand` with `suffix`.
fn document(suffix: &str) -> AkDesignDocument {
    let token = format!("theme.brand{suffix}");
    let mut doc = shadow_document();
    let mut card = doc.nodes.remove(&NodeId::new("card")).unwrap();
    card.is_artboard = true;
    card.name = "Home".to_owned();
    card.fills = vec![solid(&token)];
    card.effects[0].color_token = Some(token.clone());
    card.instance_overrides[0].value = OverrideValue::StrokePaints(vec![solid(&token)]);
    doc.nodes.insert(card.id.clone(), card);
    doc.styles.get_mut("raised").unwrap().effects[0].color_token = Some(token.clone());
    let white = VariableValue::Color(akort_design::ir::ColorRgba::new(1.0, 1.0, 1.0, 1.0));
    let theme = collection("theme", "brand", white);
    doc.collections.insert("theme".to_owned(), theme);
    let alias = VariableValue::Alias {
        collection: "theme".to_owned(),
        name: format!("brand{suffix}"),
    };
    let ui = collection("ui", "soft", alias);
    doc.collections.insert("ui".to_owned(), ui);
    doc.pages = vec![PageMeta {
        id: NodeId::new("page-1"),
        name: "Main".to_owned(),
        background: None,
        background_token: Some(token),
        root_children: vec![NodeId::new("card")],
    }];
    doc
}

/// Every reference to the token in the module with this name, by JSON text.
fn references(project: &SplitProject, folder: &str) -> Vec<String> {
    let modules = project.modules.iter();
    let modules = modules.filter(|(path, _)| path.starts_with(folder));
    let text: String = modules
        .map(|(_, module)| serde_json::to_string(&module.document).unwrap())
        .collect();
    let quoted = text.split('"');
    quoted
        .filter(|own| own.contains("brand{"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn documents_without_the_feature_keep_the_digests_of_v1_4_0() {
    let digests = compute_baseline_digests(&shadow_document());
    assert_eq!(
        digests.nodes[&NodeId::new("card")],
        "3ce8ce0478c69735be32f9cae7edc6e3d9816b40d4f67d4f73ef704c246b3c50"
    );
    assert_eq!(
        digests.styles["raised"],
        "9a406803543ab814ac6c6653b7fffaab783fba0f4b48ac081a6d6bf624f065a2"
    );
}

#[test]
fn a_digest_depends_on_the_alpha_and_not_on_the_spelling() {
    let digests = |edit: &dyn Fn(&mut AkDesignDocument)| {
        let mut doc = document("{12.5%}");
        edit(&mut doc);
        compute_baseline_digests(&doc)
    };
    let own = digests(&|_| ());
    let respelled = digests(&|doc| {
        let card = doc.nodes.get_mut(&NodeId::new("card")).unwrap();
        card.fills = vec![solid("$theme.brand{12.5%}")];
        card.effects[0].color_token = Some("$theme.brand{12.5%}".to_owned());
        let ui = doc.collections.get_mut("ui").unwrap();
        let soft = ui.variables.get_mut("soft").unwrap();
        let alias = VariableValue::Alias {
            collection: String::new(),
            name: "$theme.brand{12.5%}".to_owned(),
        };
        soft.values_by_mode.insert("default".to_owned(), alias);
    });
    assert_eq!(own, respelled);
    let other = compute_baseline_digests(&document("{13%}"));
    assert_ne!(own.nodes, other.nodes);
    assert_ne!(own.styles, other.styles);
    assert_ne!(own.variables["ui.soft"], other.variables["ui.soft"]);
}

#[test]
fn modules_qualify_the_base_and_keep_the_alpha() {
    let formatter = MockFormatter::new();
    let doc = document("{12.5%}");
    let plan = split_import(&doc, &AssetStore::default(), &formatter).expect("split import");
    let (project, digests) = plan_to_split_project(&plan, AssetStore::default());
    let expected = ["tokens.theme.brand{12.5%}"];
    let check = |project: &SplitProject| {
        let used = references(project, "screens/");
        assert_eq!(used.len(), 3, "{used:?}");
        assert!(used.iter().all(|own| own == expected[0]), "{used:?}");
        assert_eq!(references(project, "pages/"), expected);
        assert!(references(project, "tokens/").contains(&"brand{12.5%}".to_owned()));
    };
    check(&project);

    let mut edited = doc;
    let card = edited.nodes.get_mut(&NodeId::new("card")).unwrap();
    card.kind = NodeKind::Frame;
    card.width += 1.0;
    let extra = make_node("note", "note", NodeKind::Rectangle, "Note");
    edited.pages[0].root_children.push(extra.id.clone());
    edited.nodes.insert(extra.id.clone(), extra);
    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let (written, _) = plan_to_split_project(&plan, AssetStore::default());
    let mut synced = project;
    synced.modules.extend(written.modules);
    check(&synced);

    edited.pages[0].background_token = Some("theme.gone{12.5%}".to_owned());
    let error = sync_back(&edited, &synced, &digests, &formatter).unwrap_err();
    assert!(error.to_string().contains("$theme.gone/12.5%"), "{error}");
}
