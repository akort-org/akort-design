//! Faded tokens, shadow tokens and page tokens in diffs, summaries and merges.

use akort_design::ir::{
    AkDesignDocument, ColorRgba, DiffValue, Effect, EffectKind, NodeId, PaintKind, VariableValue,
};
use akort_design::vcs::{
    MergeResult, diff_documents, format_diff_ansi, format_diff_json, format_diff_markdown,
    format_textconv_summary, merge_scenes, validate_document_invariants,
};

use crate::common::{sample_base_document, solid_paint};

const SURFACE: &str = "Theme.bg.surface";

fn shadow(token: &str) -> Effect {
    Effect {
        visible: true,
        blend_mode: Default::default(),
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 8.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: Some(token.to_owned()),
    }
}

fn edited(base: &AkDesignDocument, edit: impl FnOnce(&mut AkDesignDocument)) -> AkDesignDocument {
    let mut doc = base.clone();
    edit(&mut doc);
    validate_document_invariants(&doc).expect("valid document");
    doc
}

fn with_fill(base: &AkDesignDocument, alpha: &str) -> AkDesignDocument {
    edited(base, |doc| {
        let body = doc.nodes.get_mut(&NodeId::new("body")).unwrap();
        body.fills = vec![solid_paint(
            "#0f1115",
            Some(&format!("{SURFACE}{{{alpha}}}")),
        )];
    })
}

fn with_page_token(base: &AkDesignDocument, token: &str) -> AkDesignDocument {
    edited(base, |doc| {
        doc.pages[0].background = None;
        doc.pages[0].background_token = Some(token.to_owned());
    })
}

fn merged(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> MergeResult {
    merge_scenes(base, ours, theirs).expect("merge")
}

fn body_token(doc: &AkDesignDocument) -> Option<&str> {
    match &doc.nodes[&NodeId::new("body")].fills[0].kind {
        PaintKind::Solid { token_ref, .. } => token_ref.as_deref(),
        _ => None,
    }
}

#[test]
fn diffs_and_summaries_show_the_authored_form() {
    let base = with_fill(&sample_base_document(), "20%");
    let mut head = with_page_token(&with_fill(&base, "12.5%"), "Theme.bg.surface{50%}");
    let title = head.nodes.get_mut(&NodeId::new("title")).unwrap();
    title.effects = vec![shadow("Theme.text.primary{30%}")];
    let theme = head.collections.get_mut("Theme").unwrap();
    let alias = VariableValue::Alias {
        collection: "Theme".to_owned(),
        name: "bg.surface{40%}".to_owned(),
    };
    let text = theme.variables.get_mut("text.primary").unwrap();
    text.values_by_mode.insert("light".to_owned(), alias);
    validate_document_invariants(&head).unwrap();

    let report = diff_documents(&base, &head);
    for text in [
        format_diff_json(&report).unwrap(),
        format_diff_ansi(&report),
        format_diff_markdown(&report),
    ] {
        for shown in [
            "$Theme.bg.surface/20%",
            "$Theme.bg.surface/12.5%",
            "$Theme.bg.surface/50%",
            "$Theme.text.primary/30%",
            "bg.surface/40%",
        ] {
            assert!(text.contains(shown), "{shown} in {text}");
        }
        assert!(!text.contains("%}"), "{text}");
    }
    let summary = format_textconv_summary(&head);
    assert!(summary.contains("fill=$Theme.bg.surface/12.5%"));
    assert!(summary.contains("background=$Theme.bg.surface/50%"));
    assert!(summary.contains("light=$Theme.bg.surface/40%"));
    assert!(!summary.contains("%}"), "{summary}");
}

#[test]
fn an_added_page_shows_its_token() {
    let base = sample_base_document();
    let head = edited(&base, |doc| {
        let mut page = doc.pages[0].clone();
        page.id = NodeId::new("page-2");
        page.root_children.clear();
        page.background = None;
        page.background_token = Some(format!("{SURFACE}{{50%}}"));
        doc.pages.push(page);
    });
    let text = format_diff_json(&diff_documents(&base, &head)).unwrap();
    assert!(
        text.contains(r#""background_token": "$Theme.bg.surface/50%""#),
        "{text}"
    );
    let plain = format_diff_json(&diff_documents(&head, &base)).unwrap();
    assert!(plain.contains("background_token"));
}

#[test]
fn alphas_merge_like_any_property() {
    let base = with_fill(&sample_base_document(), "20%");
    let ours = with_fill(&base, "30%");
    let clean = merged(&base, &base, &ours);
    assert!(clean.conflicts.is_empty());
    assert_eq!(body_token(&clean.document), Some("Theme.bg.surface{30%}"));

    let both = merged(&base, &ours, &with_fill(&base, "40%"));
    assert_eq!(body_token(&both.document), Some("Theme.bg.surface{30%}"));
    let [conflict] = both.conflicts.as_slice() else {
        panic!("{:?}", both.conflicts);
    };
    assert_eq!(conflict.property, "fills");
    let shown = [&conflict.base, &conflict.ours, &conflict.theirs]
        .map(DiffValue::to_compact_string)
        .concat();
    for alpha in ["/20%", "/30%", "/40%"] {
        assert!(
            shown.contains(&format!("$Theme.bg.surface{alpha}")),
            "{shown}"
        );
    }
    assert!(!shown.contains("%}"), "{shown}");
}

#[test]
fn page_tokens_merge_with_the_page_colour() {
    let base = sample_base_document();
    let token = with_page_token(&base, "Theme.bg.surface{50%}");
    let color = edited(&base, |doc| {
        doc.pages[0].background = Some(ColorRgba::from_hex("#ff0000").unwrap());
    });
    for (ours, theirs) in [(&base, &token), (&token, &base), (&token, &token)] {
        let result = merged(&base, ours, theirs);
        assert!(result.conflicts.is_empty());
        assert_eq!(result.document.pages, token.pages);
    }

    let result = merged(&base, &color, &token);
    assert_eq!(result.document.pages, color.pages);
    let [conflict] = result.conflicts.as_slice() else {
        panic!("{:?}", result.conflicts);
    };
    assert_eq!(conflict.property, "background");
    assert_eq!(conflict.theirs.as_str(), Some("$Theme.bg.surface/50%"));

    let other = with_page_token(&base, "Theme.bg.surface{60%}");
    let result = merged(
        &token,
        &other,
        &with_page_token(&base, "Theme.text.primary"),
    );
    assert_eq!(result.document.pages, other.pages);
    let [conflict] = result.conflicts.as_slice() else {
        panic!("{:?}", result.conflicts);
    };
    let shown = [&conflict.base, &conflict.ours, &conflict.theirs].map(DiffValue::as_str);
    let expected = [
        "$Theme.bg.surface/50%",
        "$Theme.bg.surface/60%",
        "$Theme.text.primary",
    ];
    assert_eq!(shown, expected.map(Some));
}

#[test]
fn a_page_colour_conflict_without_tokens_keeps_its_shape() {
    let base = sample_base_document();
    let [ours, theirs] = ["#ff0000", "#00ff00"].map(|hex| {
        edited(&base, |doc| {
            doc.pages[0].background = Some(ColorRgba::from_hex(hex).unwrap());
        })
    });
    let result = merged(&base, &ours, &theirs);
    let color = |doc: &AkDesignDocument| DiffValue::from_serializable(&doc.pages[0].background);
    assert_eq!(result.conflicts[0].ours, color(&ours));
    assert_eq!(result.conflicts[0].theirs, color(&theirs));
}

/// One side deletes a token that the other starts to use only in this way.
#[test]
fn a_deleted_token_comes_back_for_every_kind_of_use() {
    let base = edited(&sample_base_document(), |doc| {
        let theme = doc.collections.get_mut("Theme").unwrap();
        let accent = theme.variables["text.primary"].clone();
        theme.variables.insert("accent".to_owned(), accent);
    });
    let deleted = edited(&base, |doc| {
        let theme = doc.collections.get_mut("Theme").unwrap();
        theme.variables.remove("accent");
    });
    let faded = "Theme.accent{25%}";
    let uses = [
        edited(&base, |doc| {
            let body = doc.nodes.get_mut(&NodeId::new("body")).unwrap();
            body.fills = vec![solid_paint("#000000", Some(faded))];
        }),
        edited(&base, |doc| {
            let body = doc.nodes.get_mut(&NodeId::new("body")).unwrap();
            body.effects = vec![shadow(faded)];
        }),
        edited(&base, |doc| {
            let style = doc.styles.get_mut("CardFill").unwrap();
            style.effects = vec![shadow(faded)];
        }),
        with_page_token(&base, faded),
    ];
    for (index, using) in uses.iter().enumerate() {
        let result = merged(&base, &deleted, using);
        let theme = &result.document.collections["Theme"];
        assert!(theme.variables.contains_key("accent"), "use {index}");
        assert_eq!(
            result.conflicts[0].node_id, "token:Theme.accent",
            "use {index}"
        );
    }
}

#[test]
fn a_missing_token_is_reported_as_it_is_written() {
    let mut doc = sample_base_document();
    doc.pages[0].background_token = Some("Theme.gone{20%}".to_owned());
    let error = validate_document_invariants(&doc).unwrap_err().to_string();
    assert!(error.contains("`$Theme.gone/20%`"), "{error}");
    doc.pages[0].background_token = None;
    let title = doc.nodes.get_mut(&NodeId::new("title")).unwrap();
    title.effects = vec![shadow("Theme.gone{20%}")];
    let error = validate_document_invariants(&doc).unwrap_err().to_string();
    assert!(error.contains("effects[0].color_token"), "{error}");

    // An alias chain is followed through its alphas.
    let mut doc = sample_base_document();
    let theme = doc.collections.get_mut("Theme").unwrap();
    for (own, target) in [
        ("bg.surface", "text.primary{50%}"),
        ("text.primary", "bg.surface{50%}"),
    ] {
        let alias = VariableValue::Alias {
            collection: "Theme".to_owned(),
            name: target.to_owned(),
        };
        let own = theme.variables.get_mut(own).unwrap();
        own.values_by_mode.insert("dark".to_owned(), alias);
    }
    let error = validate_document_invariants(&doc).unwrap_err().to_string();
    assert!(error.contains("cycle"), "{error}");
}
