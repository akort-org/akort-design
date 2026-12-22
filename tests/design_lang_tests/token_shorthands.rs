//! Token shorthand syntax tests.

use akort_design::ir::{ModuleKind, NodeId, NodeRecord, ParseMode, ParsedModule, SizingMode};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

fn parse(src: &str) -> ParsedModule {
    AkDesignParser::new()
        .parse(src, ParseMode::Strict)
        .unwrap_or_else(|err| panic!("source must parse strictly: {err:?}\n{src}"))
}

fn roundtrip(src: &str) -> (ParsedModule, String) {
    let formatter = AkDesignFormatter::new();
    let module = parse(src);

    let formatted = formatter.format_module(&module).unwrap();
    let reparsed = parse(&formatted);
    assert_eq!(reparsed.kind, module.kind, "{formatted}");
    assert_eq!(reparsed.document, module.document, "{formatted}");
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);

    let doc_formatted = formatter.format(&module.document);
    let doc_reparsed = parse(&doc_formatted);
    assert_eq!(doc_reparsed.document, module.document, "{doc_formatted}");
    assert_eq!(formatter.format(&doc_reparsed.document), doc_formatted);

    (module, formatted)
}

fn design(node: &str) -> String {
    format!("design \"Tokens\" version=1 {{\n  {node}\n}}\n")
}

fn node<'m>(module: &'m ParsedModule, id: &str) -> &'m NodeRecord {
    &module.document.nodes[&NodeId::new(id)]
}

fn binding<'m>(module: &'m ParsedModule, id: &str, key: &str) -> Option<&'m str> {
    node(module, id)
        .variable_bindings
        .fields
        .get(key)
        .map(String::as_str)
}

#[test]
fn token_shorthands_store_canonical_keys_and_format_back() {
    let cases = [
        ("frame", "w", "width", "w"),
        ("frame", "h", "height", "h"),
        ("frame", "size", "size", "size"),
        ("text", "size", "font_size", "size"),
        ("text-path", "size", "font_size", "size"),
        ("frame", "gap", "gap", "gap"),
        ("frame", "row-gap", "counter_axis_spacing", "row-gap"),
        ("frame", "counter-gap", "counter_axis_spacing", "row-gap"),
        ("frame", "p", "padding", "p"),
        ("frame", "px", "padding_x", "px"),
        ("frame", "py", "padding_y", "py"),
        ("frame", "pt", "padding_top", "pt"),
        ("frame", "pr", "padding_right", "pr"),
        ("frame", "pb", "padding_bottom", "pb"),
        ("frame", "pl", "padding_left", "pl"),
        ("frame", "min-w", "min_width", "min-w"),
        ("frame", "max-w", "max_width", "max-w"),
        ("frame", "min-h", "min_height", "min-h"),
        ("frame", "max-h", "max_height", "max-h"),
        ("frame", "radius", "corner_radii", "radius"),
        ("frame", "opacity", "opacity", "opacity"),
        ("frame", "stroke-width", "stroke_weight", "stroke-width"),
        ("frame", "stroke-weight", "stroke_weight", "stroke-width"),
    ];
    for (kind, attr, stored_key, printed_attr) in cases {
        let head = format!("{kind} \"Box\" id=\"box\"");
        let (module, formatted) = roundtrip(&design(&format!("{head} {attr}=$space.md")));

        let mut expected = node(&parse(&design(&head)), "box").clone();
        expected
            .variable_bindings
            .fields
            .insert(stored_key.to_owned(), "space.md".to_owned());
        assert_eq!(node(&module, "box"), &expected, "{kind} {attr}");

        assert!(
            formatted.contains(&format!(" {printed_attr}=$space.md")),
            "{kind} {attr}:\n{formatted}"
        );
        assert!(!formatted.contains("bind"), "{kind} {attr}:\n{formatted}");
        assert!(
            !formatted.contains("layout="),
            "{kind} {attr}:\n{formatted}"
        );
    }
}

#[test]
fn stroke_width_token_keeps_default_weight_stroke_untouched() {
    let (module, formatted) = roundtrip(&design(
        "rect \"Box\" id=\"box\" stroke=#ff0000 stroke-width=$border.thin",
    ));
    assert_eq!(node(&module, "box").strokes.len(), 1);
    assert_eq!(node(&module, "box").strokes[0].weight, 1.0);
    assert!(
        formatted.contains(" stroke-width=$border.thin"),
        "{formatted}"
    );
    assert!(!formatted.contains("bind"), "{formatted}");
}

#[test]
fn size_tokens_fix_their_axis_and_bind_lines_keep_hug_and_fill() {
    let (fixed, fixed_fmt) = roundtrip(&design(
        "frame \"Box\" id=\"box\" w=hug w=$size.w h=fill h=$size.h",
    ));
    assert_eq!(node(&fixed, "box").layout_sizing_h, SizingMode::Fixed);
    assert_eq!(node(&fixed, "box").layout_sizing_v, SizingMode::Fixed);
    assert!(fixed_fmt.contains(" w=$size.w h=$size.h\n"), "{fixed_fmt}");

    let (flexible, flexible_fmt) = roundtrip(&design(
        "frame \"Box\" id=\"box\" w=hug h=fill { bind width = $size.w bind height = $size.h }",
    ));
    assert_eq!(node(&flexible, "box").layout_sizing_h, SizingMode::Hug);
    assert_eq!(node(&flexible, "box").layout_sizing_v, SizingMode::Fill);
    assert!(flexible_fmt.contains(" w=hug h=fill {\n"), "{flexible_fmt}");
    assert!(
        flexible_fmt.contains("bind width = $size.w\n"),
        "{flexible_fmt}"
    );
    assert!(
        flexible_fmt.contains("bind height = $size.h\n"),
        "{flexible_fmt}"
    );

    let (sized, sized_fmt) = roundtrip(&design(
        "frame \"Box\" id=\"box\" w=hug h=fill size=$size.all",
    ));
    assert_eq!(node(&sized, "box").layout_sizing_h, SizingMode::Hug);
    assert_eq!(node(&sized, "box").layout_sizing_v, SizingMode::Fill);
    assert!(
        sized_fmt.contains(" w=hug h=fill size=$size.all\n"),
        "{sized_fmt}"
    );
}

#[test]
fn instance_layout_tokens_never_create_auto_layout() {
    let attrs = "gap=$s.a row-gap=$s.b p=$s.c px=$s.d py=$s.e pt=$s.f pr=$s.g pb=$s.h pl=$s.i";
    let (module, formatted) = roundtrip(&design(&format!(
        "instance \"Card\" id=\"inst\" component=\"card\" {attrs}"
    )));
    assert_eq!(node(&module, "inst").auto_layout, None);
    assert_eq!(node(&module, "inst").variable_bindings.fields.len(), 9);
    assert!(formatted.contains(&format!(" {attrs}\n")), "{formatted}");
    assert!(!formatted.contains("layout="), "{formatted}");
    assert!(!formatted.contains("bind"), "{formatted}");
    assert_eq!(node(&parse(&formatted), "inst").auto_layout, None);
}

#[test]
fn literal_values_and_bind_lines_are_both_kept() {
    let cases = [
        ("frame", "radius=8", "corner_radii", " radius=8"),
        ("frame", "gap=4", "gap", " gap=4"),
        ("frame", "row-gap=0", "counter_axis_spacing", " row-gap=0"),
        ("frame", "p=8", "padding", " p=8"),
        ("frame", "pl=8", "padding_x", " padding=[0, 0, 0, 8]"),
        ("frame", "pt=8", "padding_top", " padding=[8, 0, 0, 0]"),
        ("frame", "w=100", "width", " w=100"),
        ("frame", "h=50", "size", " h=50"),
        ("frame", "min-w=0", "min_width", " min-w=0"),
        ("frame", "opacity=0.5", "opacity", " opacity=0.5"),
        ("frame", "stroke-width=2", "stroke_weight", " weight=2"),
        ("icon", "size=24", "size", " size=24"),
        ("icon", "size=24", "width", " size=24"),
        ("icon", "size=24", "height", " size=24"),
    ];
    for (kind, literal, stored_key, printed) in cases {
        let head = format!("{kind} \"Box\" id=\"box\" {literal}");
        let (module, formatted) = roundtrip(&design(&format!(
            "{head} {{ bind {stored_key} = $space.md }}"
        )));

        let mut expected = node(&parse(&design(&head)), "box").clone();
        expected
            .variable_bindings
            .fields
            .insert(stored_key.to_owned(), "space.md".to_owned());
        assert_eq!(node(&module, "box"), &expected, "{literal} {stored_key}");

        assert!(formatted.contains(printed), "{literal}:\n{formatted}");
        assert!(
            formatted.contains(&format!("bind {stored_key} = $space.md\n")),
            "{literal}:\n{formatted}"
        );
        assert!(!formatted.contains("=$space.md"), "{literal}:\n{formatted}");
    }
}

#[test]
fn zero_padding_axis_uses_shorthand_beside_literal_axis() {
    let (module, formatted) = roundtrip(&design(
        "frame \"Box\" id=\"box\" layout=row px=16 py=$space.sm",
    ));
    assert_eq!(binding(&module, "box", "padding_y"), Some("space.sm"));
    assert!(
        formatted.contains(" layout=row px=16 py=$space.sm\n"),
        "{formatted}"
    );
}

#[test]
fn alias_and_foreign_binding_keys_stay_verbatim_bind_lines() {
    let cases = [
        ("frame", "padding.top"),
        ("frame", "paddingLeft"),
        ("frame", "cornerRadius"),
        ("frame", "itemSpacing"),
        ("frame", "minWidth"),
        ("frame", "strokeWeight"),
        ("text", "size"),
    ];
    for (kind, key) in cases {
        let (module, formatted) = roundtrip(&design(&format!(
            "{kind} \"Box\" id=\"box\" {{ bind {key} = $space.md }}"
        )));
        assert_eq!(binding(&module, "box", key), Some("space.md"), "{key}");
        assert_eq!(node(&module, "box").variable_bindings.fields.len(), 1);
        assert!(
            formatted.contains(&format!("bind {key} = $space.md\n")),
            "{key}:\n{formatted}"
        );
        assert!(!formatted.contains("=$space.md"), "{key}:\n{formatted}");
    }
}

#[test]
fn token_names_without_ref_syntax_stay_quoted_bind_lines() {
    let (module, formatted) = roundtrip(&design(
        "frame \"Box\" id=\"box\" { bind gap = \"Space/Medium gap\" }",
    ));
    assert_eq!(binding(&module, "box", "gap"), Some("Space/Medium gap"));
    assert!(
        formatted.contains("bind gap = \"Space/Medium gap\"\n"),
        "{formatted}"
    );
}

#[test]
fn loose_roots_beside_explicit_pages_stay_loose() {
    let page = "page \"Main\" id=\"page.main\" { frame \"Home\" id=\"home\" w=100 h=50 }";
    let component = "component \"Button\" id=\"button\" w=80 h=32";
    let default_page = "page \"Page 1\" id=\"page.default\" { rect \"Box\" id=\"box\" w=1 h=1 }";
    let cases = [
        (
            design(&format!("{page}\n{component}")),
            ModuleKind::SingleFile,
            "page.default",
            "  }\n\n  component \"Button\"",
        ),
        (
            design(&format!("{component}\n{page}")),
            ModuleKind::SingleFile,
            "page.default",
            "  }\n\n  component \"Button\"",
        ),
        (
            format!("{page}\n{component}\n"),
            ModuleKind::Page,
            "page.default",
            "}\n\ncomponent \"Button\"",
        ),
        (
            format!("{default_page}\n{component}\n"),
            ModuleKind::Page,
            "page.default-2",
            "}\n\ncomponent \"Button\"",
        ),
    ];
    for (src, kind, synthetic_id, loose_text) in cases {
        let (module, formatted) = roundtrip(&src);
        assert_eq!(module.kind, kind, "{src}");
        assert_eq!(module.document.pages.len(), 2, "{src}");
        assert_eq!(module.document.pages[1].id, NodeId::new(synthetic_id));
        assert_eq!(
            module.document.pages[1].root_children,
            vec![NodeId::new("button")]
        );
        assert!(formatted.contains(loose_text), "{formatted}");
        assert!(
            !formatted.contains(&format!("page \"Page 1\" id=\"{synthetic_id}\"")),
            "{formatted}"
        );
        assert_eq!(formatted.matches("page \"").count(), 1, "{formatted}");
        assert_eq!(parse(&formatted).document.pages, module.document.pages);
    }
}

#[test]
fn explicit_default_page_beside_other_pages_stays_a_page_block() {
    let main = "page \"Main\" id=\"page.main\" { frame \"Home\" id=\"home\" w=100 h=50 }";
    let default_page = "page \"Page 1\" id=\"page.default\" { rect \"Box\" id=\"box\" w=1 h=1 }";
    for src in [
        design(&format!("{main}\n{default_page}")),
        design(&format!("{default_page}\n{main}")),
        format!("{main}\n{default_page}\n"),
    ] {
        let (module, formatted) = roundtrip(&src);
        assert_eq!(module.document.pages.len(), 2, "{src}");
        assert!(
            formatted.contains("page \"Page 1\" id=\"page.default\" {\n"),
            "{formatted}"
        );
        assert!(
            parse(&formatted)
                .spans
                .contains_key(&NodeId::new("page.default"))
        );
    }

    let leading = parse(&design(&format!("{default_page}\n{main}")));
    let doc_formatted = AkDesignFormatter::new().format(&leading.document);
    assert!(
        doc_formatted.contains("page \"Page 1\" id=\"page.default\" {\n"),
        "{doc_formatted}"
    );
}
