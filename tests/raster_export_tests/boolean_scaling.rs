//! A boolean in a resized instance has the pixels of the same boolean authored at that size.

use akort_design::raster::RenderBackend::Cpu;

use crate::boolean_cases::{FILE, cases, shoot, workspace};

#[test]
fn a_scaled_boolean_has_the_pixels_of_one_authored_at_that_size() {
    for case in cases() {
        let (_authored, authored) = workspace(&case.authored);
        let (_scaled, scaled) = workspace(&case.scaled);
        let want = shoot(&authored, Cpu, false).output;
        for direct in [false, true] {
            let got = shoot(&scaled, Cpu, direct).output;
            let label = format!("{} direct={direct}", case.name);
            assert!(got.image.pixels == want.image.pixels, "{label}");
            assert!(got.diagnostics.is_empty(), "{label}: {:?}", got.diagnostics);
        }
    }
}

#[test]
fn a_scaled_boolean_has_the_svg_path_of_one_authored_at_that_size() {
    let paths = |source: &str| {
        let (_dir, engine) = workspace(source);
        let out = engine.export_svg(FILE, Some("a"), None, None);
        let svg = out.expect("svg").svg;
        let paths = svg.split(" d=\"").skip(1);
        let paths: Vec<_> = paths
            .filter_map(|rest| rest.split('"').next().map(str::to_owned))
            .collect();
        assert!(!paths.is_empty(), "{svg}");
        paths
    };
    let cases = cases();
    let case = cases.iter().find(|case| case.scaled.contains("vector"));
    let case = case.expect("a case with a vector");
    assert_eq!(paths(&case.scaled), paths(&case.authored));
}

#[test]
fn a_pinned_boolean_keeps_its_pixels_in_a_resized_instance() {
    let case = &cases()[0];
    let pinned = case.scaled.replace(" constraints=[scale, scale]", "");
    assert_ne!(pinned, case.scaled);
    let unresized = pinned.replace("w=160 h=160", "w=40 h=40");
    let [pinned, unresized] = [pinned, unresized].map(|source| {
        let (_dir, engine) = workspace(&source);
        shoot(&engine, Cpu, false).output.image
    });
    assert!(pinned.pixels == unresized.pixels);
}
