use super::*;
use crate::ir::ProjectLimitsConfig;

fn with_cap(cap: Option<u64>) -> DesignLimits {
    DesignLimits {
        max_fig_container_bytes: cap,
        ..DesignLimits::default()
    }
}

fn assert_resolved(caller: Option<u64>, manifest: Option<Option<u64>>, expected: Option<u64>) {
    let caller_limits = with_cap(caller);
    let manifest_limits = manifest.map(with_cap);
    for allow in [false, true] {
        let resolved =
            DesignLimits::resolve_with_manifest(&caller_limits, allow, manifest_limits.as_ref());
        assert_eq!(
            resolved.max_fig_container_bytes, expected,
            "caller={caller:?} manifest={manifest:?} allow={allow}"
        );
    }
}

#[test]
fn container_cap_is_unlimited_in_every_constructor() {
    assert_eq!(DesignLimits::default().max_fig_container_bytes, None);
    assert_eq!(DesignLimits::large_file().max_fig_container_bytes, None);
    assert_eq!(DesignLimits::hard_max().max_fig_container_bytes, None);
    assert_eq!(MAX_FIG_INPUT_BYTES, 16 * 1024 * 1024);
}

#[test]
fn container_cap_clamp_keeps_none_and_raises_zero() {
    for (cap, expected) in [
        (None, None),
        (Some(0), Some(1)),
        (Some(u64::MAX), Some(u64::MAX)),
    ] {
        let clamped = with_cap(cap).clamped_to_hard_ceilings();
        assert_eq!(clamped.max_fig_container_bytes, expected);
    }
}

#[test]
fn manifest_container_cap_applies_when_caller_is_default() {
    assert_resolved(None, Some(Some(500)), Some(500));
    assert_resolved(None, Some(Some(0)), Some(1));
}

#[test]
fn manifest_never_loosens_explicit_caller_container_cap() {
    assert_resolved(Some(100), Some(Some(500)), Some(100));
    assert_resolved(Some(100), Some(None), Some(100));
}

#[test]
fn tighter_manifest_container_cap_wins() {
    assert_resolved(Some(500), Some(Some(100)), Some(100));
}

#[test]
fn container_cap_without_manifest_value_keeps_caller() {
    assert_resolved(Some(100), None, Some(100));
    assert_resolved(None, None, None);
    assert_resolved(None, Some(None), None);
}

#[test]
fn project_config_validates_container_cap() {
    let config = |cap| ProjectLimitsConfig {
        max_fig_container_bytes: cap,
        ..Default::default()
    };
    for cap in [None, Some(1), Some(u64::MAX)] {
        let limits = config(cap).to_validated_limits().expect("valid cap");
        assert_eq!(limits.max_fig_container_bytes, cap);
    }
    match config(Some(0)).to_validated_limits() {
        Err(DesignError::Validation(message)) => {
            assert_eq!(message, "limits.max_fig_container_bytes must be >= 1");
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

const LARGE_SCAN: (usize, usize) = (256 * 1024 * 1024, 500_000);
const DEFAULT_SCAN: (usize, usize) = (64 * 1024 * 1024, 50_000);

fn scan(limits: DesignLimits) -> (usize, usize) {
    (limits.max_kiwi_scan_bytes, limits.max_kiwi_scan_records)
}

#[test]
fn scan_caps_per_constructor_are_clamp_fixed_points() {
    for (limits, expected) in [
        (DesignLimits::default(), DEFAULT_SCAN),
        (DesignLimits::large_file(), LARGE_SCAN),
        (DesignLimits::hard_max(), LARGE_SCAN),
    ] {
        assert_eq!(scan(limits), expected);
        assert_eq!(scan(limits.clamped_to_hard_ceilings()), expected);
    }
}

#[test]
fn manifest_never_raises_or_directly_lowers_scan_caps() {
    let default = DesignLimits::default();
    let large = DesignLimits::large_file();
    let tiny_scan = DesignLimits {
        max_kiwi_scan_bytes: 1,
        max_kiwi_scan_records: 1,
        ..default
    };
    for allow in [false, true] {
        let resolve = |caller: &DesignLimits, manifest: Option<&DesignLimits>| {
            scan(DesignLimits::resolve_with_manifest(caller, allow, manifest))
        };
        assert_eq!(resolve(&default, Some(&large)), DEFAULT_SCAN);
        assert_eq!(resolve(&default, Some(&tiny_scan)), DEFAULT_SCAN);
        assert_eq!(resolve(&large, None), LARGE_SCAN);
        assert_eq!(resolve(&large, Some(&default)), LARGE_SCAN);
    }
}

#[test]
fn lowered_decode_cap_lowers_only_the_matching_scan_cap() {
    let large = DesignLimits::large_file();
    let low_bytes = DesignLimits {
        max_kiwi_decompressed_bytes: 1_000,
        ..large
    };
    let low_nodes = DesignLimits {
        max_node_changes: 10,
        ..large
    };
    for (lowered, expected) in [
        (low_bytes, (1_000, LARGE_SCAN.1)),
        (low_nodes, (LARGE_SCAN.0, 10)),
    ] {
        let clamped = lowered.clamped_to_hard_ceilings();
        assert_eq!(scan(clamped), expected);
        assert_eq!(clamped.clamped_to_hard_ceilings(), clamped);
        for allow in [false, true] {
            // A manifest does not lower what the caller has raised above the default, as `large_file` does for nodes.
            let from_manifest = if allow && lowered.max_node_changes < large.max_node_changes {
                LARGE_SCAN
            } else {
                expected
            };
            for (caller, manifest, expected) in [
                (&lowered, None, expected),
                (&lowered, Some(&large), expected),
                (&large, Some(&lowered), from_manifest),
            ] {
                let resolved = DesignLimits::resolve_with_manifest(caller, allow, manifest);
                assert_eq!(scan(resolved), expected, "allow={allow}");
            }
        }
    }
}

#[test]
fn scan_clamp_raises_zero_and_lowers_max() {
    for (value, expected) in [(0, (1, 1)), (usize::MAX, LARGE_SCAN)] {
        let limits = DesignLimits {
            max_kiwi_scan_bytes: value,
            max_kiwi_scan_records: value,
            ..DesignLimits::default()
        };
        assert_eq!(scan(limits.clamped_to_hard_ceilings()), expected);
    }
}

#[test]
fn default_decode_caps_do_not_cap_a_large_scan() {
    let limits = DesignLimits {
        max_kiwi_scan_bytes: LARGE_SCAN.0,
        max_kiwi_scan_records: LARGE_SCAN.1,
        ..DesignLimits::default()
    };
    assert_eq!(scan(limits.clamped_to_hard_ceilings()), LARGE_SCAN);
}
