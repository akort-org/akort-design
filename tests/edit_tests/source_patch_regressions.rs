use akort_design::edit::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, patch_source,
};
use akort_design::ir::{ColorRgba, NodeId, VariableValue};
use akort_design::limits::DesignLimits;

fn id(s: &str) -> NodeId {
    NodeId::new(s)
}

fn hex(s: &str) -> ColorRgba {
    ColorRgba::from_hex(s).expect("valid hex")
}

fn col(s: &str) -> FillValue {
    FillValue::Color(hex(s))
}

fn assert_reconstructs(source: &str, text: &str, changes: &[TextChange]) {
    for ch in changes {
        assert!(ch.range.start <= ch.range.end && ch.range.end <= source.len());
        assert!(source.is_char_boundary(ch.range.start) && source.is_char_boundary(ch.range.end));
    }
    for pair in changes.windows(2) {
        assert!(pair[0].range.end <= pair[1].range.start);
    }
    let mut rebuilt = source.to_owned();
    for ch in changes.iter().rev() {
        rebuilt.replace_range(ch.range.clone(), &ch.inserted);
    }
    assert_eq!(rebuilt, text);
}

#[test]
fn p0_1_comments_are_preserved_or_refused() {
    let limits = DesignLimits::default();

    // Narrower edit preserves block and line comments around `size=`.
    for src in [
        r#"rect id="r" size=/* rationale */ 10"#,
        "rect id=\"r\" size=// rationale\n  10",
        r#"rect id="r" size /* c1 */ = /* rationale */ 10"#,
    ] {
        let res = patch_source(
            src,
            None,
            &[EditOp::ResizeNode {
                node: id("r"),
                width: 12.0,
                height: 11.0,
            }],
            &limits,
        )
        .expect("patch_source ok");
        let SourcePatch::Patched { text, changes } = res else {
            panic!("expected Patched for commented size= `{src}`, got {res:?}");
        };
        assert_reconstructs(src, &text, &changes);
        assert!(
            text.contains("rationale"),
            "comment vanished from: {text}"
        );
    }

    // Narrower edit preserves comments inside override fill blocks (single fill and empty).
    for ov_src in [
        r#"instance "c" id="i" { override "target" { /* rationale */ fill #fff } }"#,
        r#"instance "c" id="i" { override "target" { /* rationale */ } }"#,
    ] {
        let res = patch_source(
            ov_src,
            None,
            &[EditOp::SetOverride {
                instance: id("i"),
                target_path: "target".to_owned(),
                value: OverrideEdit::Fill(col("#ffeedd")),
            }],
            &limits,
        )
        .expect("patch_source ok");
        let SourcePatch::Patched { text, changes } = res else {
            panic!("expected Patched for commented override block `{ov_src}`, got {res:?}");
        };
        assert_reconstructs(ov_src, &text, &changes);
        assert!(
            text.contains("/* rationale */"),
            "comment vanished from: {text}"
        );
        assert!(text.contains("#ffeedd"), "new color missing: {text}");
    }

    // Comment inside rgba(...) cannot be preserved by replacing the color expression -> refuse.
    for (src, op) in [
        (
            r#"rect id="r" fill=rgba(1, /* rationale */ 0, 0, 1)"#,
            EditOp::SetFill {
                node: id("r"),
                index: 0,
                value: col("#ffeedd"),
            },
        ),
        (
            r#"instance "c" id="i" { override "target" { fill rgba(1, /* rationale */ 0, 0, 1) } }"#,
            EditOp::SetOverride {
                instance: id("i"),
                target_path: "target".to_owned(),
                value: OverrideEdit::Fill(col("#ffeedd")),
            },
        ),
        (
            "design \"T\" version=1 {\n  tokens P {\n    color b = #111111\n    color a = alias(/* keep */ \"P\", \"b\")\n  }\n}\n",
            EditOp::SetToken {
                collection: "P".to_owned(),
                name: "a".to_owned(),
                mode: None,
                value: VariableValue::Color(hex("#222222")),
            },
        ),
    ] {
        let res = patch_source(src, None, &[op], &limits).expect("patch_source ok");
        assert_eq!(
            res,
            SourcePatch::Refused {
                op: 0,
                reason: EditRefusal::CommentInsideValue,
            },
            "expected CommentInsideValue for `{src}`"
        );
    }
}
