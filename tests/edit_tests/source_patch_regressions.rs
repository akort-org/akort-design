use akort_design::edit::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_to_document,
    patch_source,
};
use akort_design::engine::DesignEngine;
use akort_design::ir::{ColorRgba, NodeId, PaintKind, ParseMode, VariableValue};
use akort_design::lang::parse_source_with_limits;
use akort_design::layout::resolve_root_occurrence;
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

fn resolved_fill_colors(input: &str, node_id: &str) -> Vec<ColorRgba> {
    let dir = tempfile::tempdir().expect("tempdir");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let module =
        parse_source_with_limits(input, None, ParseMode::LosslessImport, &DesignLimits::default())
            .expect("parse");
    let resolved = engine
        .resolve_linked_view(&module.document, None, None)
        .expect("resolve");
    let occ = resolve_root_occurrence(&module.document, &resolved, &id(node_id)).expect("occ");
    occ.node
        .fills
        .iter()
        .map(|p| match p.kind {
            PaintKind::Solid { color, .. } => color,
            _ => panic!("expected solid paint, got {:?}", p.kind),
        })
        .collect()
}

#[test]
fn p0_2_second_fill_token_does_not_recolor_first_fill() {
    let limits = DesignLimits::default();
    let red = hex("#ff0000");
    let blue = hex("#0000ff");
    let dark = hex("#111111");

    // Second header fill edited to a token must not bind fill 0.
    let input = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Palette { color blue = #0000ff color other = #00aa00 }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 fill=#ff0000 fill=#00ff00\n",
        "}\n",
    );
    let op = EditOp::SetFill {
        node: id("root"),
        index: 1,
        value: FillValue::Token("blue".to_owned()),
    };
    let SourcePatch::Patched { text, changes } =
        patch_source(input, None, &[op], &limits).expect("patch ok")
    else {
        panic!("expected Patched for second header fill -> token");
    };
    assert_reconstructs(input, &text, &changes);
    assert_eq!(resolved_fill_colors(&text, "root"), vec![red, blue]);

    // Existing body preserves exact fill ordering: header fill 0, moved fill 1, body fill 2.
    let with_body = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Palette { color blue = #0000ff }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 fill=#ff0000 fill=#00ff00 {\n",
        "    fill #111111\n",
        "  }\n",
        "}\n",
    );
    let SourcePatch::Patched { text, changes } = patch_source(
        with_body,
        None,
        &[EditOp::SetFill {
            node: id("root"),
            index: 1,
            value: FillValue::Token("blue".to_owned()),
        }],
        &limits,
    )
    .expect("patch ok") else {
        panic!("expected Patched for second header fill with existing body");
    };
    assert_reconstructs(with_body, &text, &changes);
    assert_eq!(resolved_fill_colors(&text, "root"), vec![red, blue, dark]);

    // Non-text `color=` shorthand has the same implicit binding behavior and must also keep fill 0.
    let color_attr = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Palette { color blue = #0000ff }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 color=#ff0000 color=#00ff00\n",
        "}\n",
    );
    let SourcePatch::Patched { text, changes } = patch_source(
        color_attr,
        None,
        &[EditOp::SetFill {
            node: id("root"),
            index: 1,
            value: FillValue::Token("blue".to_owned()),
        }],
        &limits,
    )
    .expect("patch ok") else {
        panic!("expected Patched for color= second fill -> token");
    };
    assert_reconstructs(color_attr, &text, &changes);
    assert_eq!(resolved_fill_colors(&text, "root"), vec![red, blue]);

    // Middle header fill cannot move to body without reordering past fill 2 -> must refuse.
    let three_hdr = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Palette { color blue = #0000ff }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 fill=#ff0000 fill=#00ff00 fill=#111111\n",
        "}\n",
    );
    let res = patch_source(
        three_hdr,
        None,
        &[EditOp::SetFill {
            node: id("root"),
            index: 1,
            value: FillValue::Token("blue".to_owned()),
        }],
        &limits,
    )
    .expect("patch ok");
    assert!(
        matches!(res, SourcePatch::Refused { op: 0, .. }),
        "middle header fill -> token must be refused, got {res:?}"
    );

    // Later header token binds fill 0; editing fill 0 in place would still be overridden -> refuse.
    let later_tok = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Palette { color blue = #0000ff color other = #00aa00 }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 fill=#ff0000 fill=$other\n",
        "}\n",
    );
    let res = patch_source(
        later_tok,
        None,
        &[EditOp::SetFill {
            node: id("root"),
            index: 0,
            value: FillValue::Token("blue".to_owned()),
        }],
        &limits,
    )
    .expect("patch ok");
    assert!(
        matches!(
            res,
            SourcePatch::Refused {
                op: 0,
                reason: EditRefusal::BoundToToken { .. }
            }
        ),
        "fill 0 shadowed by later header token must refuse, got {res:?}"
    );
}

#[test]
fn p1_text_change_composition_and_seeded_random() {
    let limits = DesignLimits::default();

    // Exact review repro: inserting huge float then shortening an earlier inserted attribute.
    let src = r#"rect id="r""#;
    let ops = [
        EditOp::ResizeNode {
            node: id("r"),
            width: 2.0,
            height: f32::MAX,
        },
        EditOp::ResizeNode {
            node: id("r"),
            width: 3.0,
            height: f32::MAX,
        },
    ];
    let SourcePatch::Patched { text, changes } =
        patch_source(src, None, &ops, &limits).expect("patch ok")
    else {
        panic!("expected Patched");
    };
    assert_reconstructs(src, &text, &changes);

    // Seeded randomized sequence of many ops over a few nodes to stress TextChange composition.
    let base = concat!(
        "design \"Rand\" version=1 {\n",
        "  tokens T { color c1 = #112233 color c2 = #445566 }\n",
        "  rect id=\"a\" size=10\n",
        "  rect id=\"b\" x=1 y=2 fill=#abcdef\n",
        "  text \"hi\" id=\"t\"\n",
        "}\n",
    );
    let mut rng: u64 = 0x5EED_120C_A7E1_0001;
    let mut next_u64 = || -> u64 {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let mut seq = Vec::new();
    let nodes = ["a", "b", "t"];
    let dims = [0.0_f32, 1.0, 12.5, 999.75, 1_000_000.0, f32::MAX];
    let colors = ["#000000", "#ffffff", "#123456", "#ff00aa80", "#010203"];
    for step in 0..80 {
        let target = nodes[(next_u64() as usize) % nodes.len()];
        let kind = next_u64() % 6;
        let op = match kind {
            0 => EditOp::MoveNode {
                node: id(target),
                x: ((next_u64() % 2000) as f32) - 500.0,
                y: ((next_u64() % 2000) as f32) - 500.0,
            },
            1 => {
                let w = dims[(next_u64() as usize) % dims.len()];
                let h = if next_u64() % 3 == 0 {
                    w
                } else {
                    dims[(next_u64() as usize) % dims.len()]
                };
                EditOp::ResizeNode {
                    node: id(target),
                    width: w,
                    height: h,
                }
            }
            2 => EditOp::SetOpacity {
                node: id(target),
                opacity: ((next_u64() % 101) as f32) / 100.0,
            },
            3 => EditOp::SetFill {
                node: id(target),
                index: 0,
                value: col(colors[(next_u64() as usize) % colors.len()]),
            },
            4 => EditOp::SetText {
                node: id("t"),
                content: if step % 3 == 0 {
                    String::new()
                } else {
                    format!("s{step}-{}", "x".repeat((next_u64() % 24) as usize))
                },
            },
            _ => EditOp::SetToken {
                collection: "T".to_owned(),
                name: if next_u64() % 2 == 0 { "c1" } else { "c2" }.to_owned(),
                mode: None,
                value: VariableValue::Color(hex(colors[(next_u64() as usize) % colors.len()])),
            },
        };
        seq.push(op);
    }

    let SourcePatch::Patched { text, changes } =
        patch_source(base, None, &seq, &limits).expect("random patch ok")
    else {
        panic!("expected Patched for valid random sequence");
    };
    assert_reconstructs(base, &text, &changes);

    let mut expected =
        parse_source_with_limits(base, None, ParseMode::LosslessImport, &limits)
            .expect("parse base")
            .document;
    for op in &seq {
        apply_to_document(&mut expected, op).expect("apply");
    }
    expected.normalize();
    let actual = parse_source_with_limits(&text, None, ParseMode::LosslessImport, &limits)
        .expect("parse patched")
        .document;
    assert_eq!(actual, expected);
}

#[test]
fn p2_width_height_size_attribute_order() {
    let limits = DesignLimits::default();
    let cases = [
        (r#"rect id="r" w=5 size=10 h=20"#, 12.0_f32, 11.0_f32, None),
        (r#"rect id="r" h=20 size=10 w=5"#, 12.0, 11.0, None),
        (
            r#"rect id="r" w=5 size=/* keep */ 10 h=20"#,
            12.0,
            11.0,
            Some("/* keep */"),
        ),
        (r#"rect id="r" size=40 w=50"#, 70.0, 30.0, None),
        (r#"rect id="r" size=40 h=50"#, 70.0, 30.0, None),
    ];
    for (src, w, h, comment) in cases {
        let res = patch_source(
            src,
            None,
            &[EditOp::ResizeNode {
                node: id("r"),
                width: w,
                height: h,
            }],
            &limits,
        )
        .unwrap_or_else(|e| panic!("patch_source failed on `{src}`: {e:?}"));
        let SourcePatch::Patched { text, changes } = res else {
            panic!("expected Patched for `{src}`, got {res:?}");
        };
        assert_reconstructs(src, &text, &changes);
        if let Some(c) = comment {
            assert!(text.contains(c), "comment `{c}` missing in `{text}`");
        }
        let doc = parse_source_with_limits(&text, None, ParseMode::LosslessImport, &limits)
            .expect("parse")
            .document;
        let rec = &doc.nodes[&id("r")];
        assert_eq!(
            (rec.width, rec.height),
            (w, h),
            "wrong dims for `{src}` -> `{text}`"
        );
    }
}
