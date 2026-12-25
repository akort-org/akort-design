//! What the language cannot say is counted at import, and a build that has lost the envelope says so.

use akort_design::engine::DesignEngine;
use akort_design::ir::CapabilityDiagnostic;
use akort_design::kiwi::KiwiValue;
use tempfile::TempDir;

use crate::override_keys::{fig, instance_nc, layer_nc};

const PROTOTYPE: &str = "PrototypeNotInText";

fn only<'a>(found: &'a [CapabilityDiagnostic], code: &str) -> &'a str {
    let mut of_code = found.iter().filter(|found| found.code == code);
    let first = of_code
        .next()
        .unwrap_or_else(|| panic!("{code}: {found:?}"));
    assert_eq!(of_code.next(), None, "one line for each kind");
    &first.message
}

#[test]
fn an_import_counts_what_only_the_envelope_holds_and_a_build_without_it_warns() {
    let scrolls = |axis: u32| {
        let word = ["HORIZONTAL", "VERTICAL"][axis as usize - 1];
        vec![("scrollDirection", KiwiValue::Enum(word.to_owned(), axis))]
    };
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "1:10", scrolls(1)),
            layer_nc(11, 1, "FRAME", "1:11", scrolls(2)),
            instance_nc(12, "1:12", 10, vec![]),
        ],
        vec![],
    );
    let dir = TempDir::new().expect("temp dir");
    let path = |name: &str| dir.path().join(name);
    std::fs::write(path("in.fig"), &bytes).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine.import("in.fig", "doc").expect("import");
    let message = only(&report.diagnostics, PROTOTYPE);
    assert!(message.contains("2 occurrences"), "{message}");

    let build = || {
        let built = engine.compile_to_fig_reported("doc.akdesign", None, None);
        built.expect("build").1
    };
    let found = build();
    let quiet = |code: &str| found.iter().all(|found| found.code != code);
    assert!(quiet(PROTOTYPE) && quiet("EnvelopeMissing"), "{found:?}");

    std::fs::remove_file(path("doc.akdesign.fig-envelope.json")).expect("remove");
    let found = build();
    let message = only(&found, "EnvelopeMissing");
    assert!(message.starts_with("3 node(s)"), "{message}");
}
