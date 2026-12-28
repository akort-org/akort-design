//! Comment extraction and preservation checks driven by the `.akdesign` lexer.

use std::ops::Range;

use crate::error::DesignResult;
use crate::lang::lexer::lex_with_limits;
use crate::limits::DesignLimits;

use super::op::TextChange;

/// Returns byte spans of every comment in `source` in source order, using the lexer's token gaps.
pub(super) fn extract_comment_spans(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<Vec<Range<usize>>> {
    let tokens = lex_with_limits(source, file, limits)?;
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut prev_end = 0usize;

    for tok in &tokens {
        let gap_end = tok.start_byte.min(bytes.len());
        if gap_end > prev_end {
            scan_gap_comments(bytes, prev_end, gap_end, &mut spans);
        }
        prev_end = tok.end_byte;
    }
    Ok(spans)
}

fn scan_gap_comments(bytes: &[u8], base: usize, end: usize, out: &mut Vec<Range<usize>>) {
    let gap = &bytes[base..end];
    let mut i = 0usize;
    while i < gap.len() {
        match gap[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'/' if gap.get(i + 1) == Some(&b'/') => {
                let start = i;
                i += 2;
                while i < gap.len() && gap[i] != b'\n' {
                    i += 1;
                }
                out.push((base + start)..(base + i));
            }
            b'/' if gap.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                while i + 1 < gap.len() && !(gap[i] == b'*' && gap[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(gap.len());
                out.push((base + start)..(base + i));
            }
            _ => i += 1,
        }
    }
}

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
