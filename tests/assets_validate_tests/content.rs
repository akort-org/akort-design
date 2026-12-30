use akort_design::assets::{
    ValidationMode, check_project_strict, strict_asset_limits, validate_project_strict,
};
use akort_design::fs::JailedFs;
use akort_design::ir::{
    InstanceOverride, LintIssue, LintSeverity, NodeKind, NodeRecord, OverrideValue, SourceId,
    VectorData,
};
use akort_design::limits::RequestMemoryBudget;

use crate::common::{node, simple_doc};

const LIST: &str = "Run `akort-design icons` to list all bundled icons.";

/// The content issues of `subject`, after `check_project_strict` agreed with them.
fn found(mut subject: NodeRecord, mode: ValidationMode) -> Vec<LintIssue> {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let (limits, budget) = (strict_asset_limits(), RequestMemoryBudget::default());
    let id = subject.id.as_str().to_owned();
    subject.source_id = SourceId::new(&id).ok();
    let doc = simple_doc(vec![subject], vec![&id]);
    let result =
        validate_project_strict(&fs, &doc, &[], mode, false, &limits, &budget).expect("validation");
    let checked = check_project_strict(&fs, &doc, &[], mode, false, &limits, &budget);
    assert_eq!(checked.is_err(), result.has_errors());
    let mut issues = result.issues;
    issues.retain(|i| ["unknown-icon-name", "invalid-path-data"].contains(&i.rule.as_str()));
    assert!(
        issues
            .iter()
            .all(|i| i.node_id.as_deref() == Some(id.as_str()))
    );
    issues
}

fn icon(id: &str, name: Option<&str>) -> NodeRecord {
    let mut icon = node(id, "Glyph", NodeKind::Icon);
    icon.icon_name = name.map(str::to_owned);
    icon
}

fn vector(id: &str, data: VectorData) -> NodeRecord {
    let mut vector = node(id, "Shape", NodeKind::Vector);
    vector.vector = Some(data);
    vector
}

fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|path| (*path).to_owned()).collect()
}

#[test]
fn unknown_icons_are_errors_with_the_closest_names() {
    let strict = |name| found(icon("glyph", name), ValidationMode::StrictAuthoring);
    assert_eq!(strict(Some("chevron-right")), []);
    for (name, problem) in [
        (Some("gear"), format!("unknown icon `gear`. {LIST}")),
        (None, "the icon has no name".to_owned()),
        (Some(""), "the icon has no name".to_owned()),
    ] {
        let issues = strict(name);
        assert_eq!(issues.len(), 1, "{name:?}");
        assert_eq!(issues[0].rule, "unknown-icon-name");
        assert_eq!(issues[0].severity, LintSeverity::Error);
        assert_eq!(issues[0].message, format!("node `glyph`: {problem}"));
    }
    let typo = strict(Some("chevron-rigth"));
    let start = "node `glyph`: unknown icon `chevron-rigth`; did you mean: `chevron-right`";
    assert!(typo[0].message.starts_with(start), "{}", typo[0].message);
}

#[test]
fn unknown_icons_in_overrides_name_their_target() {
    let mut instance = node("save", "Save", NodeKind::Instance);
    instance.instance_overrides = ["serch", "search"]
        .map(|name| InstanceOverride {
            target_path: "button.icon".to_owned(),
            value: OverrideValue::Icon(name.to_owned()),
        })
        .to_vec();
    let issues = found(instance, ValidationMode::StrictAuthoring);
    let message = format!(
        "node `save` override `button.icon`: unknown icon `serch`; did you mean: `search`? {LIST}"
    );
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].message, message);
}

#[test]
fn well_formed_path_data_passes() {
    let data = VectorData {
        path_commands: paths(&[
            "M 0 0 L 10 0 L 10 10 Z",
            "m0,0 h10 v-5.5a5 5 0 0 1 3 3z",
            "",
        ]),
        outline: paths(&["M0 0C1 1 2 2 3 3"]),
        stroke_path_commands: paths(&["M 0 0 Q 1 1 2 2"]),
        baked_stroke_paths: paths(&["M0 0 1 1 2 0Z"]),
        ..VectorData::default()
    };
    assert_eq!(
        found(vector("shape", data), ValidationMode::StrictAuthoring),
        []
    );
}

#[test]
fn broken_path_data_is_reported_in_every_attribute() {
    let list = || paths(&["M 0 0 L 1 1", "M 0 0 L 10"]);
    let data = VectorData {
        path_commands: list(),
        outline: list(),
        stroke_path_commands: list(),
        baked_stroke_paths: list(),
        ..VectorData::default()
    };
    let issues = found(vector("shape", data), ValidationMode::StrictAuthoring);
    let attributes = ["path", "outline", "stroke-path", "baked-stroke-path"];
    assert_eq!(issues.len(), attributes.len());
    for (issue, attribute) in issues.iter().zip(attributes) {
        assert_eq!(issue.rule, "invalid-path-data");
        assert_eq!(issue.severity, LintSeverity::Error);
        let start =
            format!("node `shape` `{attribute}` 2: malformed SVG path data \"M 0 0 L 10\": ");
        assert!(issue.message.starts_with(&start), "{}", issue.message);
    }
    for path in [
        "L 1 1",
        "M 0 0 X 1",
        "M 0 0,, 1 1",
        "M 0 0 L 1e60 0",
        "nope",
    ] {
        let data = VectorData {
            path_commands: paths(&[path]),
            ..VectorData::default()
        };
        let issues = found(vector("shape", data), ValidationMode::StrictAuthoring);
        assert_eq!(issues.len(), 1, "{path}");
    }
}

/// As with `text-paint-conflict`: nobody wrote a record that has the id of a `.fig` file.
#[test]
fn a_lossless_check_only_warns_about_records_of_a_fig_file() {
    let broken = VectorData {
        path_commands: paths(&["M 0 0 L"]),
        ..VectorData::default()
    };
    for (id, severity) in [
        ("1:2", LintSeverity::Warning),
        ("mine", LintSeverity::Error),
    ] {
        for subject in [icon(id, Some("gear")), vector(id, broken.clone())] {
            let issues = found(subject, ValidationMode::LosslessImport);
            assert_eq!(issues.len(), 1);
            assert_eq!(issues[0].severity, severity);
        }
    }
}
