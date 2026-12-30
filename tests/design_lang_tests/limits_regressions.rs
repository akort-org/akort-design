use std::fmt::Write as _;

use akort_design::error::{DesignError, ErrorCode};
use akort_design::ir::{ModuleKind, NodeId, ParseMode, SOURCE_ID_PATTERN, is_valid_source_id};
use akort_design::lang::{
    AkDesignFormatter, AkDesignParser, lex, lex_with_limits, parse_source_with_limits,
};
use akort_design::limits::{
    DesignLimits, HARD_MAX_AST_DEPTH, MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_NODES, MAX_SOURCE_BYTES,
};
use akort_design::traits::{DesignFormatter, DesignParser};

#[test]
fn diagnostics_and_limits_report_exact_locations_and_codes() {
    let parser = AkDesignParser::new();

    let bad_hex = "design \"A\" version=1 {\n  rect \"R\" id=\"r\" fill=#12345g\n}\n";
    match parser
        .parse_with_file(bad_hex, Some("hex.akdesign"), ParseMode::Strict)
        .unwrap_err()
    {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("hex.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 24);
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let non_finite = "design \"A\" version=1 {\n  rect \"R\" id=\"r\" w=1e999\n}\n";
    assert_eq!(
        parser
            .parse(non_finite, ParseMode::Strict)
            .unwrap_err()
            .code(),
        ErrorCode::ParseError
    );

    let unterminated_str = "design \"A\" version=1 {\n  text \"oops\n}\n";
    match parser
        .parse_with_file(unterminated_str, Some("str.akdesign"), ParseMode::Strict)
        .unwrap_err()
    {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("str.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 8);
            assert!(diag.message.contains("unterminated string"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let unterminated_comment = "/* never closed\nframe \"A\" id=\"a\"";
    match lex(unterminated_comment, Some("c.akdesign")).unwrap_err() {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("c.akdesign"));
            assert_eq!(diag.line, 1);
            assert_eq!(diag.col, 1);
            assert!(diag.message.contains("unterminated block comment"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let mut deep = String::from("design \"Deep\" version=1 {\n");
    for i in 0..=MAX_AST_DEPTH {
        let _ = writeln!(deep, "frame \"f\" id=\"f-{i}\" {{");
    }
    for _ in 0..=MAX_AST_DEPTH {
        deep.push_str("}\n");
    }
    deep.push_str("}\n");
    match parser.parse(&deep, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_AST_DEPTH"),
        other => panic!("expected LimitExceeded(MAX_AST_DEPTH), got {other:?}"),
    }

    let mut many_ab = String::from("design \"Many\" version=1 {\n");
    for i in 0..=MAX_ARTBOARDS {
        let _ = writeln!(many_ab, "  artboard \"A\" id=\"ab-{i}\"");
    }
    many_ab.push_str("}\n");
    match parser.parse(&many_ab, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_ARTBOARDS"),
        other => panic!("expected LimitExceeded(MAX_ARTBOARDS), got {other:?}"),
    }

    let huge = " ".repeat(MAX_SOURCE_BYTES + 1);
    match parser.parse(&huge, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_SOURCE_BYTES"),
        other => panic!("expected LimitExceeded(MAX_SOURCE_BYTES), got {other:?}"),
    }
}

#[test]
fn explicit_default_page_preserved_and_loose_root_avoids_id_collision() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let empty_in_design = r#"
design "Empty Default Page" version=1 {
  page "Page 1" id="page.default" {}
}
"#;
    let parsed_empty_design = parser
        .parse(empty_in_design, ParseMode::Strict)
        .expect("sole empty explicit page.default in design must parse");
    assert_eq!(parsed_empty_design.document.pages.len(), 1);
    assert_eq!(
        parsed_empty_design.document.pages[0].id,
        NodeId::new("page.default")
    );
    assert!(
        parsed_empty_design.document.pages[0]
            .root_children
            .is_empty()
    );

    let fmt_empty_mod = formatter.format_module(&parsed_empty_design).unwrap();
    assert!(fmt_empty_mod.contains("page \"Page 1\" id=\"page.default\" {}"));
    let reparsed_empty_mod = parser
        .parse(&fmt_empty_mod, ParseMode::Strict)
        .expect("formatted empty page.default module must strict-reparse");
    assert_eq!(reparsed_empty_mod.document, parsed_empty_design.document);
    assert_eq!(
        formatter.format_module(&reparsed_empty_mod).unwrap(),
        fmt_empty_mod
    );

    let fmt_empty_doc = formatter.format(&parsed_empty_design.document);
    assert!(fmt_empty_doc.contains("page \"Page 1\" id=\"page.default\" {}"));
    let reparsed_empty_doc = parser
        .parse(&fmt_empty_doc, ParseMode::Strict)
        .expect("format(&doc) empty page.default must strict-reparse");
    assert_eq!(reparsed_empty_doc.document, parsed_empty_design.document);
    assert_eq!(
        formatter.format(&reparsed_empty_doc.document),
        fmt_empty_doc
    );

    let standalone_empty = "page \"Page 1\" id=\"page.default\" {}\n";
    let parsed_standalone = parser
        .parse(standalone_empty, ParseMode::Strict)
        .expect("standalone empty page.default must parse");
    assert_eq!(parsed_standalone.kind, ModuleKind::Page);
    let fmt_standalone = formatter.format_module(&parsed_standalone).unwrap();
    assert!(fmt_standalone.contains("page \"Page 1\" id=\"page.default\" {}"));
    let reparsed_standalone = parser
        .parse(&fmt_standalone, ParseMode::Strict)
        .expect("formatted standalone empty page.default must strict-reparse");
    assert_eq!(reparsed_standalone.kind, ModuleKind::Page);
    assert_eq!(reparsed_standalone.document, parsed_standalone.document);
    assert_eq!(
        formatter.format_module(&reparsed_standalone).unwrap(),
        fmt_standalone
    );

    let explicit_non_empty = r#"
page "Page 1" id="page.default" {
  rect "Box" id="box" w=10 h=10
}
"#;
    let parsed_non_empty = parser
        .parse(explicit_non_empty, ParseMode::Strict)
        .expect("explicit non-empty page.default must parse");
    assert_eq!(parsed_non_empty.kind, ModuleKind::Page);
    assert!(
        parsed_non_empty
            .spans
            .contains_key(&NodeId::new("page.default"))
    );
    let fmt_non_empty = formatter.format_module(&parsed_non_empty).unwrap();
    assert!(fmt_non_empty.contains("page \"Page 1\" id=\"page.default\" {"));
    let reparsed_non_empty = parser
        .parse(&fmt_non_empty, ParseMode::Strict)
        .expect("formatted explicit non-empty page.default must strict-reparse");
    assert_eq!(reparsed_non_empty.kind, ModuleKind::Page);
    assert!(
        reparsed_non_empty
            .spans
            .contains_key(&NodeId::new("page.default"))
    );
    assert_eq!(reparsed_non_empty.document, parsed_non_empty.document);
    assert_eq!(
        formatter.format_module(&reparsed_non_empty).unwrap(),
        fmt_non_empty
    );

    let loose_only = r#"
design "Loose Only" version=1 {
  rect "Box" id="box" w=10 h=10
}
"#;
    let parsed_loose = parser
        .parse(loose_only, ParseMode::Strict)
        .expect("loose root without explicit page must parse");
    assert!(
        !parsed_loose
            .spans
            .contains_key(&NodeId::new("page.default"))
    );
    let fmt_loose = formatter.format_module(&parsed_loose).unwrap();
    assert!(!fmt_loose.contains("page \"Page 1\" id=\"page.default\""));
    let reparsed_loose = parser
        .parse(&fmt_loose, ParseMode::Strict)
        .expect("formatted loose-only design must strict-reparse");
    assert_eq!(reparsed_loose.document, parsed_loose.document);
    assert_eq!(formatter.format_module(&reparsed_loose).unwrap(), fmt_loose);

    let explicit_plus_loose = r#"
design "Collision Avoidance" version=1 {
  page "Page 1" id="page.default" {}
  rect "Loose" id="loose" w=10 h=10
}
"#;
    let parsed_collision = parser
        .parse(explicit_plus_loose, ParseMode::Strict)
        .expect("explicit page.default plus loose root must not collide");
    assert_eq!(parsed_collision.document.pages.len(), 2);
    assert_eq!(
        parsed_collision.document.pages[0].id,
        NodeId::new("page.default")
    );
    assert_eq!(
        parsed_collision.document.pages[1].id,
        NodeId::new("page.default-2")
    );
    assert!(is_valid_source_id(
        parsed_collision.document.pages[1].id.as_str()
    ));
    let fmt_collision = formatter.format_module(&parsed_collision).unwrap();
    let reparsed_collision = parser
        .parse(&fmt_collision, ParseMode::Strict)
        .expect("formatted collision-free pages must strict-reparse");
    assert_eq!(reparsed_collision.document, parsed_collision.document);
    assert_eq!(
        formatter.format_module(&reparsed_collision).unwrap(),
        fmt_collision
    );

    let screen_default_id = "artboard \"Screen\" id=\"page.default\" w=100 h=100\n";
    let parsed_screen = parser
        .parse(screen_default_id, ParseMode::Strict)
        .expect("standalone artboard with id page.default must parse");
    assert_eq!(parsed_screen.kind, ModuleKind::Screen);
    assert_eq!(
        parsed_screen.document.pages[0].id,
        NodeId::new("page.default-2")
    );
    let fmt_screen = formatter.format_module(&parsed_screen).unwrap();
    assert!(
        !fmt_screen.contains("page \"Page 1\""),
        "standalone screen must unwrap synthetic page.default-2:\n{fmt_screen}"
    );
    let reparsed_screen = parser
        .parse(&fmt_screen, ParseMode::Strict)
        .expect("formatted standalone screen must strict-reparse");
    assert_eq!(reparsed_screen.kind, ModuleKind::Screen);
    assert_eq!(reparsed_screen.document, parsed_screen.document);
    assert_eq!(
        formatter.format_module(&reparsed_screen).unwrap(),
        fmt_screen
    );

    let explicit_default_2 = r#"
page "Page 1" id="page.default-2" {
  artboard "Screen" id="page.default" w=100 h=100
}
"#;
    let parsed_explicit_2 = parser
        .parse(explicit_default_2, ParseMode::Strict)
        .expect("explicit page.default-2 must parse");
    assert_eq!(parsed_explicit_2.kind, ModuleKind::Page);
    let fmt_explicit_2 = formatter.format_module(&parsed_explicit_2).unwrap();
    assert!(fmt_explicit_2.contains("page \"Page 1\" id=\"page.default-2\" {"));
    let reparsed_explicit_2 = parser
        .parse(&fmt_explicit_2, ParseMode::Strict)
        .expect("formatted explicit page.default-2 must strict-reparse");
    assert_eq!(reparsed_explicit_2.kind, ModuleKind::Page);
    assert_eq!(reparsed_explicit_2.document, parsed_explicit_2.document);
    assert_eq!(
        formatter.format_module(&reparsed_explicit_2).unwrap(),
        fmt_explicit_2
    );

    let reserved_lit = r#"
design "Reserved Page Default" version=1 {
  text "page.default" id="note"
}
"#;
    let parsed_reserved = parser
        .parse(reserved_lit, ParseMode::Strict)
        .expect("literal page.default must parse without colliding with synthetic page id");
    assert_eq!(
        parsed_reserved.document.pages[0].id,
        NodeId::new("page.default-2")
    );

    let bare_comp_ref = "instance \"Card\" id=\"inst\" component=page.default\n";
    let parsed_bare = parser
        .parse(bare_comp_ref, ParseMode::Strict)
        .expect("bare component=page.default must parse cleanly");
    assert_eq!(
        parsed_bare.document.pages[0].id,
        NodeId::new("page.default-2")
    );
    let fmt_bare = formatter.format_module(&parsed_bare).unwrap();
    let reparsed_bare = parser
        .parse(&fmt_bare, ParseMode::Strict)
        .expect("formatted bare component=page.default must strict-reparse");
    assert_eq!(
        reparsed_bare.document.pages[0].id,
        parsed_bare.document.pages[0].id
    );
    assert_eq!(reparsed_bare.document, parsed_bare.document);
    assert_eq!(formatter.format_module(&reparsed_bare).unwrap(), fmt_bare);
}

#[test]
fn max_ast_depth_aligns_wrapped_and_unwrapped_single_file_trees() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let build_nested = |frames: usize, with_leaf: bool, wrap_design: bool| {
        let mut src = String::new();
        if wrap_design {
            src.push_str("design \"Depth\" version=1 {\n");
        }
        for i in 0..frames {
            let _ = writeln!(src, "frame \"f\" id=\"f-{i}\" {{");
        }
        if with_leaf {
            src.push_str("rect \"leaf\" id=\"leaf\"\n");
        }
        for _ in 0..frames {
            src.push_str("}\n");
        }
        if wrap_design {
            src.push_str("}\n");
        }
        src
    };

    for wrap in [false, true] {
        let too_deep = build_nested(MAX_AST_DEPTH, true, wrap);
        match parser.parse(&too_deep, ParseMode::Strict).unwrap_err() {
            DesignError::LimitExceeded { limit, actual, max } => {
                assert_eq!(limit, "MAX_AST_DEPTH");
                assert_eq!(actual, MAX_AST_DEPTH as u64 + 1);
                assert_eq!(max, MAX_AST_DEPTH as u64);
            }
            other => panic!("expected LimitExceeded(MAX_AST_DEPTH), got {other:?}"),
        }
    }

    for (frames, with_leaf) in [(MAX_AST_DEPTH - 1, true), (MAX_AST_DEPTH, false)] {
        let src = build_nested(frames, with_leaf, false);
        let parsed = parser
            .parse(&src, ParseMode::Strict)
            .expect("depth-128 unwrapped single-file tree must parse");
        let formatted = formatter.format_module(&parsed).unwrap();
        assert!(formatted.starts_with("design \"\" version=0 {\n"));
        let reparsed = parser
            .parse(&formatted, ParseMode::Strict)
            .expect("formatted depth-128 tree with design wrapper must reparse");
        assert_eq!(reparsed.document, parsed.document);
        assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
    }
}

fn build_nested_frames(frames: usize) -> String {
    let mut src = String::new();
    for i in 0..frames {
        let _ = writeln!(src, "frame \"f\" id=\"f-{i}\" {{");
    }
    for _ in 0..frames {
        src.push_str("}\n");
    }
    src
}

fn assert_limit_err(err: DesignError, expected: &str, want_actual: u64, want_max: u64) {
    match err {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert_eq!((limit, actual, max), (expected, want_actual, want_max));
        }
        other => panic!("expected LimitExceeded({expected}), got {other:?}"),
    }
}

#[test]
fn lex_with_limits_honors_custom_and_large_file_source_bytes() {
    let tight = DesignLimits {
        max_source_bytes: 16,
        ..DesignLimits::default()
    };
    let thirty_two = " ".repeat(32);
    assert_limit_err(
        lex_with_limits(&thirty_two, None, &tight).unwrap_err(),
        "MAX_SOURCE_BYTES",
        32,
        16,
    );

    let mut over_default = " ".repeat(MAX_SOURCE_BYTES + 16);
    over_default.push_str("frame \"ok\" id=\"f.ok\"");
    let expected_len = over_default.len() as u64;
    assert_limit_err(
        lex(&over_default, None).unwrap_err(),
        "MAX_SOURCE_BYTES",
        expected_len,
        MAX_SOURCE_BYTES as u64,
    );
    assert_limit_err(
        lex_with_limits(&over_default, None, &DesignLimits::default()).unwrap_err(),
        "MAX_SOURCE_BYTES",
        expected_len,
        MAX_SOURCE_BYTES as u64,
    );
    let tokens = lex_with_limits(&over_default, None, &DesignLimits::large_file())
        .expect("large_file limits must accept source just over MAX_SOURCE_BYTES");
    assert!(tokens.len() >= 2);
}

#[test]
fn parse_source_with_limits_honors_nodes_artboards_and_ast_depth() {
    let def = DesignLimits::default();
    let large = DesignLimits::large_file();

    let build_rects = |count: usize| {
        let mut src = String::from("design \"Nodes\" version=1 {\n  page \"P\" id=\"p\" {\n");
        for i in 0..count {
            let _ = writeln!(src, "    rect \"r\" id=\"r-{i}\"");
        }
        src.push_str("  }\n}\n");
        src
    };
    let tight_nodes = DesignLimits {
        max_nodes: 3,
        ..def
    };
    assert_limit_err(
        parse_source_with_limits(&build_rects(4), None, ParseMode::Strict, &tight_nodes)
            .unwrap_err(),
        "MAX_NODES",
        4,
        3,
    );
    let many_nodes = build_rects(MAX_NODES + 1);
    assert_limit_err(
        parse_source_with_limits(&many_nodes, None, ParseMode::Strict, &def).unwrap_err(),
        "MAX_NODES",
        (MAX_NODES + 1) as u64,
        MAX_NODES as u64,
    );
    let parsed_nodes = parse_source_with_limits(&many_nodes, None, ParseMode::Strict, &large)
        .expect("large_file limits must accept MAX_NODES + 1 flat nodes");
    assert_eq!(parsed_nodes.document.nodes.len(), MAX_NODES + 1);

    let build_artboards = |count: usize| {
        let mut src = String::from("design \"Artboards\" version=1 {\n");
        for i in 0..count {
            let _ = writeln!(src, "  artboard \"A\" id=\"ab-{i}\"");
        }
        src.push_str("}\n");
        src
    };
    let tight_ab = DesignLimits {
        max_artboards: 2,
        ..def
    };
    assert_limit_err(
        parse_source_with_limits(&build_artboards(3), None, ParseMode::Strict, &tight_ab)
            .unwrap_err(),
        "MAX_ARTBOARDS",
        3,
        2,
    );
    let many_ab = build_artboards(MAX_ARTBOARDS + 1);
    assert_limit_err(
        parse_source_with_limits(&many_ab, None, ParseMode::Strict, &def).unwrap_err(),
        "MAX_ARTBOARDS",
        (MAX_ARTBOARDS + 1) as u64,
        MAX_ARTBOARDS as u64,
    );
    let parsed_ab = parse_source_with_limits(&many_ab, None, ParseMode::Strict, &large)
        .expect("large_file limits must accept MAX_ARTBOARDS + 1 artboards");
    assert_eq!(parsed_ab.document.nodes.len(), MAX_ARTBOARDS + 1);

    let tight_depth = DesignLimits {
        max_ast_depth: 4,
        ..def
    };
    assert_limit_err(
        parse_source_with_limits(
            &build_nested_frames(5),
            None,
            ParseMode::Strict,
            &tight_depth,
        )
        .unwrap_err(),
        "MAX_AST_DEPTH",
        5,
        4,
    );
    let over_default_depth = build_nested_frames(MAX_AST_DEPTH + 1);
    assert_limit_err(
        parse_source_with_limits(&over_default_depth, None, ParseMode::Strict, &def).unwrap_err(),
        "MAX_AST_DEPTH",
        (MAX_AST_DEPTH + 1) as u64,
        MAX_AST_DEPTH as u64,
    );
    let parsed_depth =
        parse_source_with_limits(&over_default_depth, None, ParseMode::Strict, &large)
            .expect("large_file limits must accept MAX_AST_DEPTH + 1 nested frames");
    assert_eq!(parsed_depth.document.nodes.len(), MAX_AST_DEPTH + 1);
}

#[test]
fn ak_design_parser_trait_parse_with_limits_and_hard_ceiling_clamping() {
    let parser = AkDesignParser::new();
    let dyn_parser: &dyn DesignParser = &parser;
    let large = DesignLimits::large_file();

    let five_deep = build_nested_frames(5);
    let tight = DesignLimits {
        max_ast_depth: 4,
        ..DesignLimits::default()
    };
    assert_limit_err(
        dyn_parser
            .parse_with_limits(&five_deep, ParseMode::Strict, &tight)
            .unwrap_err(),
        "MAX_AST_DEPTH",
        5,
        4,
    );
    assert_limit_err(
        parser
            .parse_with_file_and_limits(
                &five_deep,
                Some("deep.akdesign"),
                ParseMode::Strict,
                &tight,
            )
            .unwrap_err(),
        "MAX_AST_DEPTH",
        5,
        4,
    );

    let over_default = build_nested_frames(MAX_AST_DEPTH + 1);
    let via_trait = dyn_parser
        .parse_with_limits(&over_default, ParseMode::Strict, &large)
        .expect("trait parse_with_limits must honor large_file limits");
    assert_eq!(via_trait.document.nodes.len(), MAX_AST_DEPTH + 1);
    let via_file = parser
        .parse_with_file_and_limits(
            &over_default,
            Some("deep.akdesign"),
            ParseMode::Strict,
            &large,
        )
        .expect("parse_with_file_and_limits must honor large_file limits");
    assert_eq!(via_file.rel_path, "deep.akdesign");
    assert_eq!(via_file.document.nodes.len(), MAX_AST_DEPTH + 1);

    let over_ceiling = DesignLimits {
        max_ast_depth: usize::MAX,
        ..large
    };
    let over_ceiling_src = build_nested_frames(HARD_MAX_AST_DEPTH + 1);
    assert_limit_err(
        dyn_parser
            .parse_with_limits(&over_ceiling_src, ParseMode::Strict, &over_ceiling)
            .unwrap_err(),
        "MAX_AST_DEPTH",
        (HARD_MAX_AST_DEPTH + 1) as u64,
        HARD_MAX_AST_DEPTH as u64,
    );
    assert_limit_err(
        parser
            .parse_with_file_and_limits(
                &over_ceiling_src,
                Some("ceiling.akdesign"),
                ParseMode::Strict,
                &over_ceiling,
            )
            .unwrap_err(),
        "MAX_AST_DEPTH",
        (HARD_MAX_AST_DEPTH + 1) as u64,
        HARD_MAX_AST_DEPTH as u64,
    );
}

/// The text that messages state and the code that decides are one rule, for every short text of these characters.
#[test]
fn the_id_rule_is_the_pattern_that_messages_state() {
    let pattern = regex::Regex::new(SOURCE_ID_PATTERN).unwrap();
    let mut texts = vec![String::new()];
    for from in 0.. {
        let Some(text) = texts.get(from).cloned() else {
            break;
        };
        assert_eq!(
            is_valid_source_id(&text),
            pattern.is_match(&text),
            "{text:?}"
        );
        if text.chars().count() < 5 {
            texts.extend("a1-.A:\u{e9}".chars().map(|next| format!("{text}{next}")));
        }
    }
    assert!(is_valid_source_id("home.recent.1") && !is_valid_source_id("1.home"));
}
