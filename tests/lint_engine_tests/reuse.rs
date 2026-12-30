//! `repeated-siblings` and `repeated-paint` name work that a component or a style would state once.
use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::ir::{LintIssue, LintSeverity, McpStructuredContent, VerifyDesignParams};
use akort_design::lint::{
    LintConfig, LintPreset, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT,
    RULE_REPEATED_PAINT, RULE_REPEATED_SIBLINGS, is_style_rule,
};
use akort_design::traits::DesignService;
use tempfile::TempDir;

const FILE: &str = "d.akd";
const EDGE: &str = "linear(#ffffff80 0, #ffffff00 1)";

fn project(files: &[(&str, &str)]) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    for (file, text) in files {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, text).expect("write");
    }
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn design(before: &str, screen: &str) -> String {
    format!(
        "design \"D\" version=1 {{\n{before}\n  artboard \"Screen\" id=\"screen\" x=0 y=400 w=400 h=400 fill=#ffffff {{\n{screen}\n  }}\n}}\n"
    )
}

fn only_reuse(mut issues: Vec<LintIssue>) -> Vec<LintIssue> {
    issues.retain(|issue| [RULE_REPEATED_SIBLINGS, RULE_REPEATED_PAINT].contains(&&*issue.rule));
    issues
}

fn found_with(config: &LintConfig, source: &str) -> Vec<LintIssue> {
    let (_dir, engine) = project(&[(FILE, source)]);
    only_reuse(engine.lint(FILE, config, None, None).expect("lint").issues)
}

/// What `lint` finds, after `check` found the same.
fn found(before: &str, screen: &str) -> Vec<LintIssue> {
    let source = design(before, screen);
    let (_dir, engine) = project(&[(FILE, &source)]);
    let lint = engine.lint(FILE, &LintConfig::default(), None, None);
    let lint = only_reuse(lint.expect("lint").issues);
    let check = engine.check(FILE, ValidationMode::StrictAuthoring);
    assert_eq!(only_reuse(check.expect("check").lint.issues), lint);
    lint
}

fn messages(before: &str, screen: &str) -> Vec<String> {
    let issues = found(before, screen).into_iter();
    issues.map(|issue| issue.message).collect()
}

fn none() -> Vec<String> {
    Vec::new()
}

/// `count` nodes in rows of ten; `node` writes one from its number and its place.
fn many(count: usize, node: impl Fn(usize, &str) -> String) -> String {
    let place = |i: usize| format!("x={} y={}", i % 10 * 40, i / 10 * 40);
    let nodes: Vec<String> = (0..count).map(|i| node(i, &place(i))).collect();
    nodes.join("\n")
}

fn rects(count: usize) -> String {
    many(count, |i, at| {
        format!("rect \"R{i}\" id=\"r{i}\" {at} w=8 h=8 fill=#112233")
    })
}

fn stroked(count: usize) -> String {
    many(count, |i, at| {
        let weight = i + 1;
        format!(
            "rect \"R{i}\" id=\"r{i}\" {at} w=2{i} h=20 fill=#112233 {{ stroke {EDGE} weight={weight} }}"
        )
    })
}

#[test]
fn identical_siblings_are_one_warning_at_the_first() {
    let issues = found("", &rects(12));
    assert_eq!(issues.len(), 1, "{issues:?}");
    let issue = &issues[0];
    assert_eq!(issue.rule, RULE_REPEATED_SIBLINGS);
    assert_eq!(issue.severity, LintSeverity::Warning);
    assert_eq!(
        issue.message,
        "12 identical `rect` siblings under `Screen`: extract a component"
    );
    assert_eq!(issue.node_id.as_deref(), Some("r0"));
    assert_eq!((issue.file.as_deref(), issue.line), (Some(FILE), Some(4)));
    let hint = issue.fix_hint.as_deref().expect("hint");
    assert!(hint.contains("`instance`") && hint.contains("fill pattern"));
    assert!(!is_style_rule(&issue.rule) && !is_style_rule(RULE_REPEATED_PAINT));
}

#[test]
fn few_siblings_and_instances_are_no_finding() {
    assert_eq!(messages("", &rects(5)), none());
    let component = r##"component "Dot" id="dot" x=0 y=0 w=8 h=8 fill=#112233"##;
    let instances = many(12, |i, at| {
        format!("instance \"I{i}\" id=\"i{i}\" component=\"dot\" {at}")
    });
    assert_eq!(messages(component, &instances), none());
}

#[test]
fn every_kind_that_draws_counts() {
    let nodes = [
        ("ellipse", "w=8 h=8 fill=#112233", ""),
        (
            "vector",
            "w=8 h=8 path=\"M 0 0 L 8 8 L 0 8 Z\" fill=#112233",
            "",
        ),
        (
            "frame",
            "w=20 h=20",
            "{ rect \"In\" id=\"ID.in\" x=2 y=2 w=4 h=4 fill=#112233 }",
        ),
    ];
    for (kind, attributes, body) in nodes {
        let screen = many(6, |i, at| {
            let body = body.replace("ID", &format!("n{i}"));
            format!("{kind} \"N{i}\" id=\"n{i}\" {at} {attributes} {body}")
        });
        let expected = format!("6 identical `{kind}` siblings under `Screen`: extract a component");
        assert_eq!(messages("", &screen), [expected]);
    }
    let icons = many(6, |i, at| {
        format!("icon \"zap\" id=\"n{i}\" {at} size=16 color=#112233")
    });
    assert_eq!(
        messages("", &icons),
        ["6 identical `icon` siblings under `Screen`: extract a component"]
    );
}

#[test]
fn siblings_that_draw_differently_are_not_identical() {
    let screens = [
        many(8, |i, at| {
            format!("rect \"N\" id=\"n{i}\" {at} w=8 h=8 fill=#11223{i}")
        }),
        many(8, |i, at| {
            format!("rect \"N\" id=\"n{i}\" {at} w=1{i} h=8 fill=#112233")
        }),
        many(8, |i, at| {
            let icon = if i % 2 == 0 { "zap" } else { "check" };
            format!("icon \"{icon}\" id=\"n{i}\" {at} size=16 color=#112233")
        }),
        many(8, |i, at| {
            format!(
                "frame \"N\" id=\"n{i}\" {at} w=20 h=20 {{ rect \"In\" id=\"n{i}.in\" x={i} y=2 w=4 h=4 fill=#112233 }}"
            )
        }),
        many(8, |i, at| {
            format!("text \"Same\" id=\"n{i}\" {at} w=30 h=20 size=12 color=#112233")
        }),
        many(8, |i, at| {
            format!("rect \"N\" id=\"n{i}\" {at} w=8 h=8 fill=#112233 visible=false")
        }),
    ];
    for screen in screens {
        assert_eq!(messages("", &screen), none(), "{screen}");
    }
}

#[test]
fn two_groups_of_one_parent_are_two_findings() {
    let ellipses = many(7, |i, at| {
        format!("ellipse \"E{i}\" id=\"e{i}\" {at} w=8 h=8 fill=#112233")
    });
    let mut all = messages("", &format!("{}\n{ellipses}", rects(6)));
    all.sort();
    assert_eq!(
        all,
        [
            "6 identical `rect` siblings under `Screen`: extract a component",
            "7 identical `ellipse` siblings under `Screen`: extract a component",
        ]
    );
}

#[test]
fn parents_are_components_and_pages_but_not_booleans() {
    let city = |kind: &str| {
        format!(
            "{kind} \"City\" id=\"city\" x=0 y=0 w=400 h=80 {{\n{}\n}}",
            rects(12)
        )
    };
    let uses = many(3, |i, _| {
        format!(
            "instance \"C{i}\" id=\"c{i}\" component=\"city\" x=0 y={}",
            i * 100
        )
    });
    assert_eq!(
        messages(&city("component"), &uses),
        ["12 identical `rect` siblings under `City`: extract a component"]
    );
    assert_eq!(messages("", &city("boolean")), none());

    let issues = found(&rects(6), "");
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(
        (issues[0].file.as_deref(), issues[0].line),
        (Some(FILE), Some(2))
    );
}

#[test]
fn a_subtree_that_another_rule_reports_is_not_reported_again() {
    let cards = many(6, |i, at| {
        let part = |n: usize| format!("rect \"P{n}\" x={} y=2 w=4 h=4 fill=#11223{n}", n * 6);
        let parts = [part(0), part(1), part(2)].join("\n");
        format!("frame \"Card\" id=\"n{i}\" {at} w=20 h=20 {{\n{parts}\n}}")
    });
    let source = design("", &cards);
    let (_dir, engine) = project(&[(FILE, &source)]);
    let mut config = LintConfig::default();
    let report = engine.lint(FILE, &config, None, None).expect("lint");
    let duplicates = report.issues.iter();
    let duplicates = duplicates.filter(|issue| issue.rule == RULE_NO_DUPLICATE_SUBTREE);
    assert_eq!(duplicates.count(), 1);
    assert_eq!(only_reuse(report.issues), Vec::new());

    for rule in [RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT] {
        config.disabled_rules.insert(rule.to_owned());
    }
    assert_eq!(found_with(&config, &source).len(), 1);
}

#[test]
fn one_inline_gradient_on_many_nodes_is_one_warning() {
    let issues = found("", &stroked(5));
    assert_eq!(issues.len(), 1, "stroke weights differ: {issues:?}");
    let issue = &issues[0];
    assert_eq!(issue.rule, RULE_REPEATED_PAINT);
    assert_eq!(issue.severity, LintSeverity::Warning);
    assert_eq!(
        issue.message,
        "same inline gradient stroke repeated on 5 nodes: extract a shared @style"
    );
    assert_eq!(issue.node_id.as_deref(), Some("r0"));
    let hint = issue.fix_hint.as_deref().expect("hint");
    assert!(hint.contains("styles { paint \"name\" { fill linear(...) } }"));
    assert!(hint.contains("`stroke=@name`"));
    assert_eq!(messages("", &stroked(3)), none());
}

#[test]
fn fills_are_counted_apart_from_strokes() {
    let filled = |paints: &str| {
        many(4, |i, at| {
            format!("rect \"R{i}\" id=\"r{i}\" {at} w=2{i} h=20 {{ {paints} }}")
        })
    };
    assert_eq!(
        messages("", &filled(&format!("fill {EDGE}"))),
        ["same inline gradient fill repeated on 4 nodes: extract a shared @style"]
    );
    assert_eq!(
        messages("", &filled("fill #112233\nfill #44556680")),
        ["same inline 2-paint fill repeated on 4 nodes: extract a shared @style"]
    );
    let halves = many(4, |i, at| {
        let slot = if i < 2 { "fill" } else { "stroke" };
        format!("rect \"R{i}\" id=\"r{i}\" {at} w=2{i} h=20 {{ {slot} {EDGE} }}")
    });
    assert_eq!(messages("", &halves), none());
}

#[test]
fn shared_styles_and_single_solids_are_no_repeated_paint() {
    let styles = format!("styles {{ paint \"glass.edge\" {{ fill {EDGE} }} }}");
    let shared = |slot: &str| {
        many(5, |i, at| {
            format!("rect \"R{i}\" id=\"r{i}\" {at} w=2{i} h=20 {slot}=@glass.edge")
        })
    };
    assert_eq!(messages(&styles, &shared("stroke")), none());
    assert_eq!(messages(&styles, &shared("fill")), none());
    let solids = many(20, |i, at| {
        format!(
            "rect \"R{i}\" id=\"r{i}\" {at} w={} h=20 fill=#112233 stroke=#445566",
            i + 9
        )
    });
    assert_eq!(messages("", &solids), none());
}

#[test]
fn an_instance_counts_only_with_a_paint_of_its_own() {
    let component = format!("component \"Chip\" id=\"chip\" x=0 y=0 w=20 h=20 {{ fill {EDGE} }}");
    let uses = |paint: &str| {
        many(4, |i, at| {
            format!("instance \"I{i}\" id=\"i{i}\" component=\"chip\" {at} {{ fill {paint} }}")
        })
    };
    assert_eq!(messages(&component, &uses(EDGE)), none());
    assert_eq!(
        messages(&component, &uses("linear(#000000 0, #ffffff 1)")),
        ["same inline gradient fill repeated on 4 nodes: extract a shared @style"]
    );
}

#[test]
fn the_config_silences_and_tunes_each_rule() {
    let screen = format!(
        "frame \"A\" id=\"a\" x=0 y=0 w=400 h=80 {{\n{}\n}}",
        rects(6)
    ) + &format!(
        "frame \"B\" id=\"b\" x=0 y=100 w=400 h=80 {{\n{}\n}}",
        stroked(4).replace("id=\"r", "id=\"s")
    );
    let source = design("", &screen);
    let rules = |config: &LintConfig| -> Vec<String> {
        let issues = found_with(config, &source).into_iter();
        issues.map(|issue| issue.rule).collect()
    };
    let default = LintConfig::default();
    assert_eq!(
        rules(&default),
        [RULE_REPEATED_PAINT, RULE_REPEATED_SIBLINGS]
    );
    let without = |rule: &str| {
        let mut config = default.clone();
        config.disabled_rules.insert(rule.to_owned());
        config
    };
    assert_eq!(
        rules(&without(RULE_REPEATED_PAINT)),
        [RULE_REPEATED_SIBLINGS]
    );
    assert_eq!(
        rules(&without(RULE_REPEATED_SIBLINGS)),
        [RULE_REPEATED_PAINT]
    );

    let least = |siblings, paints| LintConfig {
        min_repeated_siblings: Some(siblings),
        min_repeated_paints: Some(paints),
        ..LintConfig::default()
    };
    assert_eq!(rules(&least(7, 5)), none());
    assert_eq!(rules(&least(6, 5)), [RULE_REPEATED_SIBLINGS]);
    // One node repeats nothing, so the least threshold is two.
    assert_eq!(rules(&least(0, 0)), rules(&least(2, 2)));

    let strict = found_with(&LintConfig::for_preset(LintPreset::Strict), &source);
    assert!(strict.iter().all(|i| i.severity == LintSeverity::Error));
}

#[test]
fn a_scoped_lint_keeps_a_group_with_a_member_inside() {
    let screen = format!(
        "frame \"A\" id=\"a\" x=0 y=0 w=400 h=80 {{\n{}\n}}\nrect \"Lone\" id=\"lone\" x=0 y=200 w=9 h=9 fill=#112233",
        rects(6)
    );
    let source = design("", &screen);
    let (_dir, engine) = project(&[(FILE, &source)]);
    let scoped = |node: &str| {
        let params = VerifyDesignParams::Lint {
            node_id: Some(node.to_owned()),
            preset: None,
            theme_mode: None,
            all_modes: false,
            all_viewports: false,
            max_matrix: None,
        };
        let result = DesignService::verify_design(&engine, FILE, &params).expect("mcp lint");
        let McpStructuredContent::VerifyLint(content) = result.structured_content() else {
            panic!("expected lint content");
        };
        only_reuse(content.issues.clone()).len()
    };
    assert_eq!([scoped("a"), scoped("r3"), scoped("lone")], [1, 1, 0]);
}

/// The designs of a guide: each block alone, and the blocks with `file=` together.
fn documented(text: &str) -> Vec<Vec<(String, String)>> {
    let mut alone = Vec::new();
    let mut together = Vec::new();
    for block in text.split("\n```akd").skip(1) {
        let (info, rest) = block.split_once('\n').expect("fence");
        if info.starts_with('-') {
            continue;
        }
        let (body, _) = rest.split_once("\n```").expect("closed fence");
        let file = info
            .split_whitespace()
            .find_map(|w| w.strip_prefix("file="));
        match file {
            Some(file) => together.push((file.to_owned(), body.to_owned())),
            None => alone.push(vec![(FILE.to_owned(), body.to_owned())]),
        }
    }
    alone.extend((!together.is_empty()).then_some(together));
    alone
}

#[test]
fn documented_designs_repeat_nothing() {
    let mut designs = documented(include_str!("../../docs/README.md"));
    let in_patterns = documented(include_str!("../../docs/patterns.md"));
    assert!(designs.len() == 1 && in_patterns.len() >= 5);
    designs.extend(in_patterns);
    let minimal = include_str!("../fixtures/minimal.akdesign");
    designs.push(vec![(FILE.to_owned(), minimal.to_owned())]);
    for files in designs {
        let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (&**f, &**t)).collect();
        let (_dir, engine) = project(&files);
        for (file, _) in &files {
            let report = engine.lint(file, &LintConfig::default(), None, None);
            assert_eq!(
                only_reuse(report.expect("lint").issues),
                Vec::new(),
                "{file}"
            );
        }
    }
}
