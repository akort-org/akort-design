use super::errors::{decode_error_to_design, entry_error_to_design};
use super::{context_rect, non_transparent_bounds, pixel_for_point};
use crate::engine::cache::list_entry::{EntryBuildError, MAX_LIST_ENTRY_BYTES};
use crate::engine::list_render::EntryCaptureError;
use crate::error::DesignError;
use crate::ir::RgbaImage;
use crate::kiwi::convert::MAX_VERIFIED_IMAGE_BYTES;
use crate::raster::display_list::NodesLost;
use crate::raster::display_list::codec::{
    ListDecodeError, ListEncodeError, MAX_BOOLEAN_DEPTH, MAX_LIST_NESTING, MAX_REPLAY_DEPTH,
};

#[test]
fn pixel_for_point_rejects_non_finite_and_out_of_bounds_with_size() {
    for (x, y) in [
        (f32::NAN, 1.0),
        (1.0, f32::INFINITY),
        (f32::NEG_INFINITY, 0.0),
        (-0.1, 0.0),
        (0.0, -1.0),
        (100.0, 0.0),
        (0.0, 50.0),
        (50.0, 25.0),
    ] {
        let err = pixel_for_point(x, y, 2.0, [100, 50]).expect_err("must reject");
        assert!(matches!(err, DesignError::InvalidParams(_)), "{err}");
        assert!(err.to_string().contains("100x50"), "{err}");
    }
    assert_eq!(pixel_for_point(0.0, 0.0, 2.0, [100, 50]).unwrap(), [0, 0]);
    assert_eq!(pixel_for_point(-0.0, 0.0, 1.0, [100, 50]).unwrap(), [0, 0]);
    assert_eq!(
        pixel_for_point(49.9, 24.9, 2.0, [100, 50]).unwrap(),
        [99, 49]
    );
}

#[test]
fn context_rect_clamps_to_picture_edges() {
    assert_eq!(context_rect([50, 50], [200, 200], 24), ([26, 26], [49, 49]));
    assert_eq!(context_rect([5, 5], [200, 200], 24), ([0, 0], [30, 30]));
    assert_eq!(
        context_rect([199, 199], [200, 200], 24),
        ([175, 175], [25, 25])
    );
    assert_eq!(context_rect([10, 10], [20, 20], 0), ([10, 10], [1, 1]));
    assert_eq!(context_rect([3, 4], [10, 12], u32::MAX), ([0, 0], [10, 12]));
}

#[test]
fn non_transparent_bounds_finds_tight_alpha_box() {
    let mut img = RgbaImage {
        width: 4,
        height: 4,
        pixels: vec![0; 4 * 4 * 4],
        budget_guard: Default::default(),
    };
    assert_eq!(non_transparent_bounds(&img), None);
    // Mark (1, 2) and (3, 3) non-transparent.
    img.pixels[(2 * 4 + 1) * 4 + 3] = 1;
    img.pixels[(3 * 4 + 3) * 4 + 3] = 255;
    assert_eq!(non_transparent_bounds(&img), Some(([1, 2], [3, 2])));
}

#[test]
fn entry_error_maps_typed_refusals_without_string_parsing() {
    let limit_cases = [
        (
            EntryCaptureError::Encode(ListEncodeError::TooDeep {
                limit: MAX_REPLAY_DEPTH,
            }),
            "MAX_REPLAY_DEPTH",
            (MAX_REPLAY_DEPTH as u64) + 1,
            MAX_REPLAY_DEPTH as u64,
        ),
        (
            EntryCaptureError::Encode(ListEncodeError::TooDeep {
                limit: MAX_LIST_NESTING,
            }),
            "MAX_LIST_NESTING",
            (MAX_LIST_NESTING as u64) + 1,
            MAX_LIST_NESTING as u64,
        ),
        (
            EntryCaptureError::Encode(ListEncodeError::TooDeep {
                limit: MAX_BOOLEAN_DEPTH,
            }),
            "MAX_BOOLEAN_DEPTH",
            (MAX_BOOLEAN_DEPTH as u64) + 1,
            MAX_BOOLEAN_DEPTH as u64,
        ),
        (
            EntryCaptureError::Encode(ListEncodeError::TooLarge {
                limit: MAX_LIST_ENTRY_BYTES,
            }),
            "MAX_LIST_ENTRY_BYTES",
            (MAX_LIST_ENTRY_BYTES as u64) + 1,
            MAX_LIST_ENTRY_BYTES as u64,
        ),
        (
            EntryCaptureError::Build(EntryBuildError::TooLarge {
                actual: 70_000_000,
                limit: MAX_LIST_ENTRY_BYTES,
            }),
            "MAX_LIST_ENTRY_BYTES",
            70_000_000,
            MAX_LIST_ENTRY_BYTES as u64,
        ),
        (
            EntryCaptureError::Build(EntryBuildError::ImagesTooLarge {
                actual: 200_000_000,
                limit: MAX_VERIFIED_IMAGE_BYTES,
            }),
            "MAX_VERIFIED_IMAGE_BYTES",
            200_000_000,
            MAX_VERIFIED_IMAGE_BYTES as u64,
        ),
        (
            EntryCaptureError::Encode(ListEncodeError::NoNodes(NodesLost::TooMuchMemory {
                limit: 134_217_728,
            })),
            "MAX_FRAME_METADATA_BYTES",
            134_217_729,
            134_217_728,
        ),
        (
            EntryCaptureError::MetadataLimit(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: 150_000_000,
                max: 134_217_728,
            }),
            "MAX_FRAME_METADATA_BYTES",
            150_000_000,
            134_217_728,
        ),
    ];
    for (reason, expected_limit, expected_actual, expected_max) in limit_cases {
        let err = entry_error_to_design(Some(reason));
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded { limit, actual, max }
                    if limit == expected_limit && actual == expected_actual && max == expected_max
            ),
            "unexpected error: {err}"
        );
    }

    let icon_err = entry_error_to_design(Some(EntryCaptureError::Encode(
        ListEncodeError::ReadsFiles {
            icon: "https://example.com/a.svg".to_owned(),
        },
    )));
    assert!(matches!(icon_err, DesignError::Render(_)), "{icon_err}");
    assert!(icon_err.to_string().contains("https://example.com/a.svg"));

    let scale_err =
        entry_error_to_design(Some(EntryCaptureError::Encode(ListEncodeError::BadScale {
            node: "n1".to_owned(),
        })));
    assert!(matches!(scale_err, DesignError::Render(_)), "{scale_err}");
    assert!(scale_err.to_string().contains("n1"));

    let decode_deep = decode_error_to_design(ListDecodeError::TooDeep {
        limit: MAX_LIST_NESTING,
        at: 12,
    });
    assert!(matches!(
        decode_deep,
        DesignError::LimitExceeded {
            limit: "MAX_LIST_NESTING",
            actual,
            max,
        } if actual == (MAX_LIST_NESTING as u64) + 1 && max == MAX_LIST_NESTING as u64
    ));
}
