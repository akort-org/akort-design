use super::errors::entry_error_to_limit;
use super::{context_rect, non_transparent_bounds, pixel_for_point};
use crate::error::DesignError;
use crate::ir::RgbaImage;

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
fn entry_error_maps_codec_and_metadata_refusals_to_limit_exceeded() {
    let cases = [
        (
            Some("display list exceeds maximum nesting depth of 60"),
            "MAX_REPLAY_DEPTH",
            61,
            60,
        ),
        (
            Some("display list exceeds maximum nesting depth of 32"),
            "MAX_LIST_NESTING",
            33,
            32,
        ),
        (
            Some("display list exceeds maximum nesting depth of 256"),
            "MAX_BOOLEAN_DEPTH",
            257,
            256,
        ),
        (
            Some("encoded display list exceeds limit of 67108864 bytes"),
            "MAX_LIST_ENTRY_BYTES",
            67108865,
            67108864,
        ),
        (
            Some("cache entry is 70000000 bytes, over limit 67108864"),
            "MAX_LIST_ENTRY_BYTES",
            70000000,
            67108864,
        ),
        (
            Some("retained image ranges are 200000000 bytes, over limit 134217728"),
            "MAX_VERIFIED_IMAGE_BYTES",
            200000000,
            134217728,
        ),
        (
            Some("display list has no node table (TooMuchMemory { limit: 134217728 })"),
            "MAX_FRAME_METADATA_BYTES",
            134217729,
            134217728,
        ),
        (
            Some("limit exceeded for MAX_PEAK_REQUEST_BYTES: actual 150000000 > max 134217728"),
            "MAX_FRAME_METADATA_BYTES",
            150000000,
            134217728,
        ),
    ];
    for (reason, expected_limit, expected_actual, expected_max) in cases {
        let err = entry_error_to_limit(reason);
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded { limit, actual, max }
                    if limit == expected_limit && actual == expected_actual && max == expected_max
            ),
            "unexpected error for {reason:?}: {err}"
        );
    }
}
