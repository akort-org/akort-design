use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;

use tempfile::TempDir;

use akort_design::edit::{EditOp, EditRefusal, FillValue};
use akort_design::engine::edit::EditOutcome;
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{ColorRgba, NodeId, ThemeOverlay, VariableValue};

struct Project {
    dir: TempDir,
    engine: DesignEngine,
}

impl Project {
    fn new(tokens: &str) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let source = format!(
            "design \"D\" version=1 {{\n{tokens}\n  artboard \"Root\" id=\"root\" w=16 h=16 fill=#ffffff\n}}\n"
        );
        fs::write(dir.path().join("main.akdesign"), source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        Self { dir, engine }
    }

    fn source(&self) -> String {
        fs::read_to_string(self.dir.path().join("main.akdesign")).expect("read")
    }

    fn renders(&self, modes: &[(&str, &str)]) -> bool {
        let active_modes: BTreeMap<String, String> = modes
            .iter()
            .map(|(col, mode)| ((*col).to_owned(), (*mode).to_owned()))
            .collect();
        let request = RenderRequest {
            overlay: Some(ThemeOverlay {
                active_modes,
                ..ThemeOverlay::default()
            }),
            ..RenderRequest::default()
        };
        self.engine
            .render_direct("main.akdesign", Some("root"), &request)
            .is_ok()
    }

    fn apply(&self, op: EditOp) -> Result<(), String> {
        let before = self.source();
        match self.engine.apply_edits("main.akdesign", &[op]) {
            Ok(EditOutcome::Committed(_)) => {
                assert_ne!(self.source(), before);
                Ok(())
            }
            Ok(EditOutcome::Refused {
                reason: EditRefusal::BreaksProject(reason),
                ..
            }) => {
                assert_eq!(self.source(), before);
                Err(reason)
            }
            other => panic!("unexpected outcome {other:?}"),
        }
    }
}

fn alias(token: (&str, &str), mode: Option<&str>, target: (&str, &str)) -> EditOp {
    EditOp::SetToken {
        collection: token.0.to_owned(),
        name: token.1.to_owned(),
        mode: mode.map(str::to_owned),
        value: VariableValue::Alias {
            collection: target.0.to_owned(),
            name: target.1.to_owned(),
        },
    }
}

#[test]
fn a_cycle_over_two_modes_is_refused() {
    let project = Project::new(
        "tokens P { color a = #ff0000 dark=#00ff00 }\ntokens Q { color b = #ff0000 dark=alias(\"P\", \"a\") }",
    );
    let dark = [("P", "dark"), ("Q", "dark")];
    assert!(project.renders(&dark));
    let reason = project
        .apply(alias(("P", "a"), Some("dark"), ("Q", "b")))
        .expect_err("cycle with both in dark");
    assert!(reason.contains("P.a -> Q.b -> P.a"), "{reason}");
    assert!(reason.contains("P=dark, Q=dark"), "{reason}");
    assert!(project.renders(&dark));
}

#[test]
fn the_same_edges_in_modes_that_exclude_each_other_are_allowed() {
    let project = Project::new(concat!(
        "tokens P { color a = #ff0000 dark=#00ff00 dim=#000011\n",
        "color c = #ff0000 dim=$a }\n",
        "tokens Q { color b = #ff0000 dark=alias(\"P\", \"c\") }",
    ));
    // P.a leads on in `dark`, P.c only in `dim`.
    project
        .apply(alias(("P", "a"), Some("dark"), ("Q", "b")))
        .expect("P is never dark and dim at once");
    for p in ["default", "dark", "dim"] {
        for q in ["default", "dark"] {
            assert!(project.renders(&[("P", p), ("Q", q)]), "P={p} Q={q}");
        }
    }
}

#[test]
fn a_cycle_over_three_collections_is_refused() {
    let project = Project::new(concat!(
        "tokens P { color a = #ff0000 dark=#00ff00 }\n",
        "tokens Q { color b = #ff0000 high=alias(\"R\", \"c\") }\n",
        "tokens R { color c = #ff0000 wide=alias(\"P\", \"a\") }",
    ));
    let reason = project
        .apply(alias(("P", "a"), Some("dark"), ("Q", "b")))
        .expect_err("cycle");
    assert!(reason.contains("P=dark, Q=high, R=wide"), "{reason}");
}

#[test]
fn a_self_alias_is_refused_in_any_mode() {
    for mode in [None, Some("dark"), Some("new")] {
        let project = Project::new("tokens P { color a = #ff0000 dark=#00ff00 }");
        let reason = project
            .apply(alias(("P", "a"), mode, ("P", "a")))
            .expect_err("self alias");
        assert!(reason.contains("P.a -> P.a"), "{reason}");
    }
}

#[test]
fn a_mode_without_a_value_follows_the_changed_default() {
    // Q.b has no `dark`, so its default leads back in both modes.
    let project = Project::new(
        "tokens P { color a = #ff0000 dark=#00ff00 }\ntokens Q { color b = #ff0000 color d = #000000 dark=#111111 }",
    );
    project
        .apply(alias(("P", "a"), Some("dark"), ("Q", "b")))
        .expect("no cycle yet");
    let reason = project
        .apply(alias(("Q", "b"), None, ("P", "a")))
        .expect_err("cycle in P=dark");
    assert!(reason.contains("P=dark"), "{reason}");
}

#[test]
fn a_project_broken_elsewhere_can_still_be_edited() {
    let project = Project::new(
        "tokens P { color a = #ff0000 color x = $y color y = $x color ok = #123456 float gap = 4 }",
    );
    assert!(!project.renders(&[]));
    project
        .apply(alias(("P", "a"), None, ("P", "ok")))
        .expect("the cycle x, y is not this edit's");
    let fill = |token: &str| EditOp::SetFill {
        node: NodeId::new("root"),
        index: 0,
        value: FillValue::Token(token.to_owned()),
    };
    for bad in ["missing", "gap"] {
        project.apply(fill(bad)).expect_err("unusable fill token");
    }
    project.apply(fill("ok")).expect("usable fill token");
    project
        .apply(alias(("P", "a"), None, ("P", "a")))
        .expect_err("a new cycle in a broken project");
    project
        .apply(EditOp::SetToken {
            collection: "P".to_owned(),
            name: "y".to_owned(),
            mode: None,
            value: VariableValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        })
        .expect("the repair");
    assert!(project.renders(&[]));
}

#[test]
fn the_check_gives_up_at_its_bound_and_says_so() {
    // Two ways on at each of 20 collections: a million combinations of modes.
    let mut tokens = String::from("tokens S { color start = #000000 }\n");
    for at in 0..20 {
        let _ = writeln!(tokens, "tokens L{at} {{");
        for name in ["a", "b"] {
            if at == 19 {
                let _ = writeln!(tokens, "color {name} = #ffffff");
            } else {
                let next = at + 1;
                let _ = writeln!(
                    tokens,
                    "color {name} = alias(\"L{next}\", \"a\") other=alias(\"L{next}\", \"b\")"
                );
            }
        }
        tokens.push_str("}\n");
    }
    let project = Project::new(&tokens);
    let reason = project
        .apply(alias(("S", "start"), None, ("L0", "a")))
        .expect_err("too much to check");
    assert!(reason.contains("not verified"), "{reason}");
}
