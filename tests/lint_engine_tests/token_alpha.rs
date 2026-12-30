//! Faded tokens and page tokens in the contrast rule, and shadow tokens in the hashes of duplicates.

use akort_design::ir::{ColorRgba, NodeId, OverrideValue, VariableValue, VisualField};
use akort_design::ir::{Effect, LayerVisualOverride};
use akort_design::lint::dedup::compute_subtree_merkle_hash;
use akort_design::lint::{RULE_WCAG_CONTRAST, lint_view};

use crate::common::{
    black, config_only, insert_node, make_doc_with_page, make_text_node, solid_paint, white,
};
use crate::shadow_document::shadow_document;

/// The number of contrast errors of black text on a page with this background and token.
fn errors(text_token: Option<&str>, page: ColorRgba, page_token: Option<&str>) -> usize {
    let (mut doc, mut resolved) = make_doc_with_page(Some(page));
    doc.pages[0].background_token = page_token.map(str::to_owned);
    let values = &mut resolved.tokens.values;
    values.insert("t.ink".to_owned(), VariableValue::Color(black()));
    values.insert("t.paper".to_owned(), VariableValue::Color(white()));
    let mut text = make_text_node("label", "Label", "Hi", 14.0, 400, black());
    text.fills = vec![solid_paint(black())];
    if let akort_design::ir::PaintKind::Solid { token_ref, .. } = &mut text.fills[0].kind {
        *token_ref = text_token.map(str::to_owned);
    }
    insert_node(&mut doc, &mut resolved, text, Some("page-1"), None);
    let report = lint_view(&doc, &resolved, None, &config_only(RULE_WCAG_CONTRAST));
    report.issues.len()
}

#[test]
fn the_alpha_of_a_token_counts_in_the_contrast() {
    assert_eq!(errors(Some("t.ink"), white(), None), 0);
    assert_eq!(errors(Some("t.ink{90%}"), white(), None), 0);
    assert_eq!(errors(Some("t.ink{20%}"), white(), None), 1);
}

#[test]
fn a_page_token_is_the_backdrop() {
    assert_eq!(errors(None, white(), None), 0);
    assert_eq!(errors(None, white(), Some("t.ink")), 1);
    assert_eq!(errors(None, black(), None), 1);
    assert_eq!(errors(None, black(), Some("t.paper")), 0);
    // A faded page shows the white behind it.
    assert_eq!(errors(None, white(), Some("t.ink{10%}")), 0);
}

#[test]
fn shadow_tokens_change_the_hash_only_where_they_are() {
    let card = NodeId::new("card");
    let doc = shadow_document();
    let plain = compute_subtree_merkle_hash(&doc, &card).unwrap();
    // The hash that v1.4.0 gives.
    assert_eq!(
        plain,
        "e999ed6631aac41fbfdbae5223ecd32503ca6269c06a8d32838cc4ca81d4ecc7"
    );
    let mut seen = vec![plain];
    for token in ["t.ink", "t.ink{20%}", "t.ink{30%}"] {
        let bind = |effects: &mut Vec<Effect>| effects[0].color_token = Some(token.to_owned());
        let mut own = doc.clone();
        bind(&mut own.nodes.get_mut(&card).unwrap().effects);
        seen.extend(compute_subtree_merkle_hash(&own, &card));

        let mut own = doc.clone();
        let node = own.nodes.get_mut(&card).unwrap();
        let mut effects = node.effects.clone();
        bind(&mut effects);
        if let OverrideValue::Layer(layer) = &mut node.instance_overrides[0].value {
            let fields = vec![VisualField::Effects(effects.into())];
            layer.visual = Some(Box::new(LayerVisualOverride::new(fields)));
        }
        seen.extend(compute_subtree_merkle_hash(&own, &card));
    }
    assert_eq!(seen.len(), 7);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 7);
}
