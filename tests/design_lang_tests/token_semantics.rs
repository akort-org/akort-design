//! Token semantic annotation parsing and formatting tests.

use akort_design::ir::{
    ModuleKind, NodeId, NumberSemantic, ParseMode, ParsedModule, VariableDef, VariableType,
    VariableValue,
};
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
    (module, formatted)
}

fn var<'m>(module: &'m ParsedModule, name: &str) -> &'m VariableDef {
    &module.document.collections["Core"].variables[name]
}

fn assert_float_semantics(module: &ParsedModule, expected: &[(&str, Option<NumberSemantic>)]) {
    for (name, semantic) in expected {
        let def = var(module, name);
        assert_eq!(def.var_type, VariableType::Float, "{name}");
        assert_eq!(def.semantic, *semantic, "{name}");
    }
}

const ALL_NUMBER_KEYWORDS: [(&str, Option<NumberSemantic>); 5] = [
    ("a.space", Some(NumberSemantic::Space)),
    ("b.radius", Some(NumberSemantic::Radius)),
    ("c.size", Some(NumberSemantic::Size)),
    ("d.float", None),
    ("e.number", None),
];

#[test]
fn tokens_block_keeps_number_semantics_across_modes() {
    let (module, formatted) = roundtrip(
        r#"
tokens "Core" modes=[compact, cozy, roomy] {
  space a.space = 4 cozy=8 roomy=12
  radius b.radius = 2 cozy=4 roomy=6
  size c.size = 12 cozy=14 roomy=16
  float d.float = 0.5 cozy=0.75 roomy=1
  number e.number = 1 cozy=2 roomy=3
}
"#,
    );
    assert_eq!(module.kind, ModuleKind::Token);
    assert_float_semantics(&module, &ALL_NUMBER_KEYWORDS);
    for line in [
        "  space a.space = 4 cozy=8 roomy=12\n",
        "  radius b.radius = 2 cozy=4 roomy=6\n",
        "  size c.size = 12 cozy=14 roomy=16\n",
        "  float d.float = 0.5 cozy=0.75 roomy=1\n",
        "  float e.number = 1 cozy=2 roomy=3\n",
    ] {
        assert!(formatted.contains(line), "missing {line:?} in\n{formatted}");
    }
    assert!(!formatted.contains("number e.number"));
}

#[test]
fn theme_only_module_keeps_number_semantics_in_every_mode() {
    let (module, formatted) = roundtrip(
        r#"
theme "Core" mode=compact {
  space a.space = 4
  radius b.radius = 2
  size c.size = 12
  float d.float = 0.5
  number e.number = 1
}

theme-override "Core" mode=cozy {
  space a.space = 8
  radius b.radius = 4
  size c.size = 14
  float d.float = 0.75
  number e.number = 2
}
"#,
    );
    assert_eq!(module.kind, ModuleKind::Theme);
    assert_float_semantics(&module, &ALL_NUMBER_KEYWORDS);
    assert!(!formatted.contains("tokens "), "{formatted}");
    for line in [
        "  space a.space = 4\n",
        "  space a.space = 8\n",
        "  radius b.radius = 2\n",
        "  radius b.radius = 4\n",
        "  size c.size = 12\n",
        "  size c.size = 14\n",
        "  float d.float = 0.75\n",
        "  float e.number = 1\n",
        "  float e.number = 2\n",
    ] {
        assert!(formatted.contains(line), "missing {line:?} in\n{formatted}");
    }
}

#[test]
fn split_theme_collection_keeps_number_semantics_in_both_blocks() {
    let (module, formatted) = roundtrip(
        r#"
tokens "Core" modes=[light, dark] default=dark {
  space a.space = 4 light=6
  radius b.radius = 2 light=3
  size c.size = 12 light=13
  float d.float = 0.5 light=0.6
  number e.number = 1 light=2
}

theme-override "Core" mode=contrast {
  space a.space = 8
  radius b.radius = 4
  radius z.only = 9
}
"#,
    );
    assert_eq!(module.kind, ModuleKind::Theme);
    assert_float_semantics(&module, &ALL_NUMBER_KEYWORDS);
    assert_float_semantics(&module, &[("z.only", Some(NumberSemantic::Radius))]);
    let (base, overrides) = formatted
        .split_once("theme-override \"Core\" mode=contrast {\n")
        .expect("split path must emit a theme-override block");
    assert!(base.contains("tokens \"Core\" modes=[light, dark] default=dark {\n"));
    for line in [
        "  space a.space = 4 light=6\n",
        "  radius b.radius = 2 light=3\n",
        "  size c.size = 12 light=13\n",
        "  float d.float = 0.5 light=0.6\n",
        "  float e.number = 1 light=2\n",
    ] {
        assert!(base.contains(line), "missing {line:?} in\n{formatted}");
    }
    assert!(!base.contains("z.only"), "{formatted}");
    for line in [
        "  space a.space = 8\n",
        "  radius b.radius = 4\n",
        "  radius z.only = 9\n",
    ] {
        assert!(overrides.contains(line), "missing {line:?} in\n{formatted}");
    }
}

#[test]
fn override_semantics_merge_first_wins() {
    let (module, formatted) = roundtrip(
        r#"
tokens "Core" modes=[base] {
  float adopts = 1
  space keeps.radius = 2
  space keeps.untyped = 3
  space keeps.float = 4
  string text.token = "a"
  string text.other = "b"
}

theme-override "Core" mode=alt {
  space adopts = 10
  radius keeps.radius = 20
  keeps.untyped = 30
  float keeps.float = 40
  space text.token = $text.other
}
"#,
    );
    assert_float_semantics(
        &module,
        &[
            ("adopts", Some(NumberSemantic::Space)),
            ("keeps.radius", Some(NumberSemantic::Space)),
            ("keeps.untyped", Some(NumberSemantic::Space)),
            ("keeps.float", Some(NumberSemantic::Space)),
        ],
    );
    let text_token = var(&module, "text.token");
    assert_eq!(text_token.var_type, VariableType::String);
    assert_eq!(text_token.semantic, None);
    assert!(formatted.contains("  space adopts = 1\n"), "{formatted}");
    assert!(
        formatted.contains("  space keeps.radius = 20\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("  string text.token = $text.other\n"),
        "{formatted}"
    );
}

#[test]
fn aliases_and_descriptions_survive_on_semantic_tokens() {
    let (module, formatted) = roundtrip(
        r#"
tokens "Core" modes=[light, dark] {
  space gap = 8 dark=$gap.base description="Default gap"
  space gap.base = 4
  radius corner = alias("Primitives", "r.md") description="Card corner"
  size body description="Unassigned size"
}
"#,
    );
    assert_float_semantics(
        &module,
        &[
            ("gap", Some(NumberSemantic::Space)),
            ("gap.base", Some(NumberSemantic::Space)),
            ("corner", Some(NumberSemantic::Radius)),
            ("body", Some(NumberSemantic::Size)),
        ],
    );
    assert_eq!(
        var(&module, "gap").values_by_mode.get("dark"),
        Some(&VariableValue::Alias {
            collection: "Core".to_owned(),
            name: "gap.base".to_owned(),
        })
    );
    for line in [
        "  space gap = 8 dark=$gap.base description=\"Default gap\"\n",
        "  radius corner = alias(\"Primitives\", \"r.md\") description=\"Card corner\"\n",
        "  size body description=\"Unassigned size\"\n",
    ] {
        assert!(formatted.contains(line), "missing {line:?} in\n{formatted}");
    }

    let (theme, theme_formatted) = roundtrip(
        r#"
theme-override "Core" mode=dark {
  space gap = $gap.base description="Default gap"
  space gap.base = 4
}
"#,
    );
    assert_eq!(theme.kind, ModuleKind::Theme);
    assert_float_semantics(&theme, &[("gap", Some(NumberSemantic::Space))]);
    assert!(
        theme_formatted.contains("  space gap = $gap.base description=\"Default gap\"\n"),
        "{theme_formatted}"
    );
}

#[test]
fn text_size_token_prints_inline_only_without_a_literal() {
    for keyword in ["text", "text-path"] {
        let (module, formatted) = roundtrip(&format!(
            r#"
design "Text Size" version=1 {{
  tokens "Core" {{
    size type.body = 14
  }}
  page "P" id="p" {{
    {keyword} "Hello" id="hello" size=$type.body
  }}
}}
"#
        ));
        let node = &module.document.nodes[&NodeId::new("hello")];
        assert_eq!(
            node.variable_bindings
                .fields
                .get("font_size")
                .map(String::as_str),
            Some("type.body")
        );
        assert!(formatted.contains(" size=$type.body"), "{formatted}");
        assert!(!formatted.contains("bind "), "{formatted}");
    }

    let (module, formatted) = roundtrip(
        r#"
design "Text Size" version=1 {
  page "P" id="p" {
    text "Hello" id="hello" size=20 {
      bind font_size = $type.body
    }
  }
}
"#,
    );
    let node = &module.document.nodes[&NodeId::new("hello")];
    assert_eq!(node.text.as_ref().unwrap().default_style.font_size, 20.0);
    assert!(formatted.contains(" size=20"), "{formatted}");
    assert!(!formatted.contains("size=$"), "{formatted}");
    assert!(
        formatted.contains("bind font_size = $type.body\n"),
        "{formatted}"
    );
}

#[test]
fn canonical_sources_without_semantics_format_to_themselves() {
    let tokens = r##"design "Plain" version=1 {
  tokens "Core" modes=[dark, light] {
    bool beta = true light=false
    color bg = #0f1115 light=#ffffff description="Surface"
    float gap = 16 light=12
    string label = "Akort"
  }
}
"##;
    let (_, formatted) = roundtrip(tokens);
    assert_eq!(formatted, tokens);

    let theme = r##"theme-override "Core" mode=dark {
  bool beta = true
  color bg = #0f1115 description="Surface"
  float gap = 16
  string label = "Akort"
}

theme-override "Core" mode=light {
  bool beta = false
  color bg = #ffffff
  float gap = 12
}
"##;
    let (module, formatted) = roundtrip(theme);
    assert_eq!(module.kind, ModuleKind::Theme);
    assert_eq!(formatted, theme);
}
