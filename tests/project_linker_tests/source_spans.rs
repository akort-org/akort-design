use std::collections::BTreeMap;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ModuleKind, NodeId, NodeKind, PageMeta, ParseMode, ParsedModule, SourceSpan,
    UseDecl,
};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_button_component_module, make_node, make_tokens_module, write_module,
};

fn line_col_at(src: &str, byte_offset: usize) -> (u32, u32) {
    assert!(src.is_char_boundary(byte_offset));
    let mut line = 1u32;
    let mut col = 1u32;
    for ch in src[..byte_offset].chars() {
        if ch == '\n' {
            line += 1;
            col = 1;
        } else if ch != '\r' {
            col += 1;
        }
    }
    (line, col)
}

fn expected_keyword(kind: NodeKind, is_artboard: bool) -> &'static str {
    match kind {
        NodeKind::Frame if is_artboard => "artboard",
        NodeKind::Section => "section",
        NodeKind::Component => "component",
        NodeKind::ComponentSet => "component-set",
        NodeKind::Frame => "frame",
        NodeKind::Group => "group",
        NodeKind::BooleanOperation => "boolean",
        NodeKind::Rectangle => "rect",
        NodeKind::RoundedRectangle => "rounded-rect",
        NodeKind::Ellipse => "ellipse",
        NodeKind::Line => "line",
        NodeKind::Polygon => "polygon",
        NodeKind::Star => "star",
        NodeKind::Vector => "vector",
        NodeKind::Text => "text",
        NodeKind::TextPath => "text-path",
        NodeKind::Slice => "slice",
        NodeKind::Icon => "icon",
        NodeKind::Image => "image",
        NodeKind::Instance => "instance",
        other => panic!("unexpected node kind in span test: {other:?}"),
    }
}

fn assert_span_matches_source(src: &str, label: &str, span: &SourceSpan, keyword: &str) {
    assert!(
        span.start_byte < span.end_byte && span.end_byte <= src.len(),
        "{label}: invalid byte range {}..{} for len {}",
        span.start_byte,
        span.end_byte,
        src.len()
    );
    assert!(
        src.is_char_boundary(span.start_byte) && src.is_char_boundary(span.end_byte),
        "{label}: non-char-boundary span {}..{}",
        span.start_byte,
        span.end_byte
    );
    let slice = &src[span.start_byte..span.end_byte];
    let after_kw = slice.strip_prefix(keyword).unwrap_or_else(|| {
        panic!("{label}: span slice {slice:?} does not start with keyword {keyword:?}")
    });
    assert!(
        after_kw.is_empty()
            || after_kw
                .chars()
                .next()
                .is_some_and(|ch| ch.is_whitespace() || ch == '{'),
        "{label}: keyword {keyword:?} not cleanly delimited in {slice:?}"
    );
    let (line, col) = line_col_at(src, span.start_byte);
    assert_eq!(span.line, line, "{label}: line mismatch");
    assert_eq!(span.col, col, "{label}: col mismatch");
    assert_eq!(span.position(), Some((line, col)), "{label}: position()");
}

fn assert_nested_within(
    parent_label: &str,
    parent: &SourceSpan,
    child_label: &str,
    child: &SourceSpan,
) {
    assert!(
        parent.start_byte <= child.start_byte && child.end_byte <= parent.end_byte,
        "{child_label} ({}..{}) must lie within {parent_label} ({}..{})",
        child.start_byte,
        child.end_byte,
        parent.start_byte,
        parent.end_byte
    );
}

fn assert_module_spans(src: &str, module: &ParsedModule) {
    for page in &module.document.pages {
        let label = format!("page {}", page.id.as_str());
        let page_span = module
            .spans
            .get(&page.id)
            .unwrap_or_else(|| panic!("missing span for {label}"));
        assert_span_matches_source(src, &label, page_span, "page");
        for child_id in &page.root_children {
            let child_span = module
                .spans
                .get(child_id)
                .unwrap_or_else(|| panic!("missing span for child {}", child_id.as_str()));
            assert_nested_within(&label, page_span, child_id.as_str(), child_span);
        }
    }

    for (node_id, node) in &module.document.nodes {
        let label = format!("node {}", node_id.as_str());
        let node_span = module
            .spans
            .get(node_id)
            .unwrap_or_else(|| panic!("missing span for {label}"));
        assert_span_matches_source(
            src,
            &label,
            node_span,
            expected_keyword(node.kind, node.is_artboard),
        );
        for child_id in &node.children {
            let child_span = module
                .spans
                .get(child_id)
                .unwrap_or_else(|| panic!("missing span for child {}", child_id.as_str()));
            assert_nested_within(&label, node_span, child_id.as_str(), child_span);
        }
    }
}

#[test]
fn source_span_file_only_position_and_json_roundtrip() {
    let file_only = SourceSpan::file_only("components/button.akdesign");
    assert_eq!(file_only.file, "components/button.akdesign");
    assert_eq!(file_only.start_byte, 0);
    assert_eq!(file_only.end_byte, 0);
    assert_eq!(file_only.line, 0);
    assert_eq!(file_only.col, 0);
    assert_eq!(file_only.position(), None);

    let no_line = SourceSpan {
        file: "components/button.akdesign".to_owned(),
        start_byte: 4,
        end_byte: 9,
        line: 0,
        col: 3,
    };
    assert_eq!(no_line.position(), None);

    let positioned = SourceSpan {
        file: "screens/home.akdesign".to_owned(),
        start_byte: 12,
        end_byte: 48,
        line: 2,
        col: 5,
    };
    assert_eq!(positioned.position(), Some((2, 5)));

    let file_only_json = serde_json::to_string(&file_only).expect("serialize file_only");
    assert_eq!(
        file_only_json,
        r#"{"file":"components/button.akdesign","start_byte":0,"end_byte":0,"line":0,"col":0}"#
    );
    let file_only_back: SourceSpan =
        serde_json::from_str(&file_only_json).expect("deserialize file_only");
    assert_eq!(file_only_back, file_only);

    let positioned_json = serde_json::to_string(&positioned).expect("serialize positioned");
    assert_eq!(
        positioned_json,
        r#"{"file":"screens/home.akdesign","start_byte":12,"end_byte":48,"line":2,"col":5}"#
    );
    let positioned_back: SourceSpan =
        serde_json::from_str(&positioned_json).expect("deserialize positioned");
    assert_eq!(positioned_back, positioned);
}

#[test]
fn parsed_single_file_spans_match_keywords_positions_and_nesting() {
    let lf_src = concat!(
        "// Üst açıklama — 🎨\n",
        "/* Çok satırlı\n",
        "   yorum: café — 日本語 */\n",
        "page \"Ana Sayfa — ✓\" id=\"page.main\" {\n",
        "  /* inline yorum özet */ artboard \"Vitrin 🏠\" id=\"screen.home\" w=320 h=240 {\n",
        "    frame \"Kutu — İçerik\" id=\"home.box\" w=200 h=100 {\n",
        "      rect \"Şerit\" id=\"home.stripe\" w=120 h=16\n",
        "      text \"Merhaba Dünya 🌍\" id=\"home.title\" w=180 h=24\n",
        "    }\n",
        "  }\n",
        "  /* bileşen */ component \"Rozet — ★\" id=\"comp.badge\" w=80 h=32 {\n",
        "    text \"Yeni ✨\" id=\"comp.badge.label\" w=60 h=18\n",
        "  }\n",
        "}\n",
    );
    let crlf_src = lf_src.replace('\n', "\r\n");
    let parser = AkDesignParser::new();

    for (label, src) in [("lf", lf_src), ("crlf", crlf_src.as_str())] {
        let parsed = parser
            .parse_with_file(src, Some("single.akdesign"), ParseMode::Strict)
            .unwrap_or_else(|err| panic!("{label} parse failed: {err}"));
        assert_module_spans(src, &parsed);
        for (id, span) in &parsed.spans {
            assert_eq!(span.file, "single.akdesign", "{label} node {}", id.as_str());
        }
    }
}

#[test]
fn linked_multi_module_project_spans_match_sources_with_comments_crlf_and_unicode() {
    let tokens_src = concat!(
        "// Renkler — şğüöçİ\r\n",
        "tokens \"Core\" modes=[base] {\r\n",
        "  color color.primary = #112233\r\n",
        "}\r\n",
    );
    let button_src = concat!(
        "/* Düğme bileşeni 🎨 */\r\n",
        "use \"tokens/base.akdesign\" as t\r\n",
        "/* ön yorum */ component \"Düğme — ✓\" id=\"btn.root\" w=120 h=40 {\r\n",
        "  rect \"Arka Plan\" id=\"btn.bg\" w=120 h=40 fill=$t.color.primary\r\n",
        "  text \"Gönder 🚀\" id=\"btn.label\" w=80 h=20\r\n",
        "}\r\n",
    );
    let page_src = concat!(
        "// Ana ekran — café\r\n",
        "use \"components/button.akdesign\" as btn\r\n",
        "page \"Örnek Ekran ★\" id=\"page.home\" {\r\n",
        "  /* başlık */ artboard \"Anasayfa 🏠\" id=\"home.board\" w=390 h=844 {\r\n",
        "    frame \"Üst Alan — İ\" id=\"home.header\" w=390 h=120 {\r\n",
        "      text \"Hoş Geldiniz 🌍\" id=\"home.greeting\" w=200 h=28\r\n",
        "      instance \"Birincil Düğme\" id=\"home.cta\" component=\"btn::btn.root\" w=120 h=40\r\n",
        "    }\r\n",
        "  }\r\n",
        "}\r\n",
    );

    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    fs.write_atomic(MANIFEST_FILE, b"name = \"span-project\"\n")
        .expect("write manifest");
    fs.write_atomic("tokens/base.akdesign", tokens_src.as_bytes())
        .expect("write tokens");
    fs.write_atomic("components/button.akdesign", button_src.as_bytes())
        .expect("write button");
    fs.write_atomic("pages/home.akdesign", page_src.as_bytes())
        .expect("write page");

    let sources: BTreeMap<&str, &str> = BTreeMap::from([
        ("tokens/base.akdesign", tokens_src),
        ("components/button.akdesign", button_src),
        ("pages/home.akdesign", page_src),
    ]);

    let parser = AkDesignParser::new();
    let graph = load_project_graph(&fs, &parser, "pages/home.akdesign", ParseMode::Strict)
        .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    let spans = &linked.source_index.node_to_file;
    let prov_spans = &linked
        .document
        .provenance
        .as_ref()
        .expect("provenance")
        .node_sources;
    assert_eq!(spans, prov_spans);

    for page in &linked.document.pages {
        let label = format!("page {}", page.id.as_str());
        let page_span = spans
            .get(&page.id)
            .unwrap_or_else(|| panic!("missing span for {label}"));
        let src = sources
            .get(page_span.file.as_str())
            .unwrap_or_else(|| panic!("unexpected file {}", page_span.file));
        assert_span_matches_source(src, &label, page_span, "page");
        for child_id in &page.root_children {
            let child_span = spans
                .get(child_id)
                .unwrap_or_else(|| panic!("missing span for child {}", child_id.as_str()));
            if child_span.file == page_span.file {
                assert_nested_within(&label, page_span, child_id.as_str(), child_span);
            }
        }
    }

    for (node_id, node) in &linked.document.nodes {
        let label = format!("node {}", node_id.as_str());
        let node_span = spans
            .get(node_id)
            .unwrap_or_else(|| panic!("missing span for {label}"));
        let src = sources
            .get(node_span.file.as_str())
            .unwrap_or_else(|| panic!("unexpected file {}", node_span.file));
        assert_span_matches_source(
            src,
            &label,
            node_span,
            expected_keyword(node.kind, node.is_artboard),
        );
        for child_id in &node.children {
            let child_span = spans
                .get(child_id)
                .unwrap_or_else(|| panic!("missing span for child {}", child_id.as_str()));
            if child_span.file == node_span.file {
                assert_nested_within(&label, node_span, child_id.as_str(), child_span);
            }
        }
    }
}

#[test]
fn linked_unparsed_module_nodes_and_pages_get_file_only_spans() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"file-only-spans\"\n")
        .expect("write manifest");
    write_module(&fs, "tokens/base.akdesign", &make_tokens_module());
    write_module(
        &fs,
        "components/button.akdesign",
        &make_button_component_module(),
    );

    let mut label_node = make_node("page.node", NodeKind::Text, "Unspanned");
    label_node.parent = None;
    let mut nodes = BTreeMap::new();
    nodes.insert(label_node.id.clone(), label_node);

    let page_module = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "components/button.akdesign".to_owned(),
            alias: "btn".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.unspanned"),
                name: "Unspanned".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("page.node")],
            }],
            nodes,
            ..Default::default()
        },
        spans: BTreeMap::new(),
        ..Default::default()
    };
    write_module(&fs, "pages/unspanned.akdesign", &page_module);

    let graph = load_project_graph(&fs, &parser, "pages/unspanned.akdesign", ParseMode::Strict)
        .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    let btn_root = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("button.root"))
        .expect("button.root span");
    assert_eq!(btn_root.file, "components/button.akdesign");
    assert_eq!(btn_root.position(), Some((2, 1)));

    let btn_label = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("button.label"))
        .expect("button.label span");
    assert_eq!(
        btn_label,
        &SourceSpan::file_only("components/button.akdesign")
    );
    assert_eq!(btn_label.position(), None);

    let page_span = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.unspanned"))
        .expect("page.unspanned span");
    assert_eq!(
        page_span,
        &SourceSpan::file_only("pages/unspanned.akdesign")
    );
    assert_eq!(page_span.position(), None);

    let page_node = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.node"))
        .expect("page.node span");
    assert_eq!(
        page_node,
        &SourceSpan::file_only("pages/unspanned.akdesign")
    );
    assert_eq!(page_node.position(), None);
}
