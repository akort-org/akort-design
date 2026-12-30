//! Checks that an edit leaves the comments of an `.akd` source alone.

use std::ops::Range;

use super::op::TextChange;

/// Returns `true` if any edit range overlaps a comment, splits one, or appends onto a line comment.
pub(super) fn edits_touch_comment(
    source: &str,
    edits: &[TextChange],
    comment_spans: &[Range<usize>],
) -> bool {
    let bytes = source.as_bytes();
    for edit in edits {
        for c in comment_spans {
            if edit.range.start < c.end && c.start < edit.range.end {
                return true;
            }
            if edit.range.start == edit.range.end {
                let pos = edit.range.start;
                if pos > c.start && pos < c.end {
                    return true;
                }
                if pos == c.end && bytes[c.start..c.end].starts_with(b"//") {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks that `new_source` has the exact same comments as `old_source`, in order and byte for byte.
pub(super) fn comments_equal(
    old_source: &str,
    old_spans: &[Range<usize>],
    new_source: &str,
    new_spans: &[Range<usize>],
) -> bool {
    if old_spans.len() != new_spans.len() {
        return false;
    }
    let old_bytes = old_source.as_bytes();
    let new_bytes = new_source.as_bytes();
    old_spans
        .iter()
        .zip(new_spans.iter())
        .all(|(a, b)| old_bytes[a.clone()] == new_bytes[b.clone()])
}
