//! Where new text goes in a source: lines in node bodies, their line ending, and the gaps between words.

use std::ops::Range;

use crate::lang::parser::syntax::NodeSyntax;

use super::op::TextChange;

/// Puts `line` behind the `{` of `body`: as a line of its own if the brace ends its line.
pub(super) fn insert_first_in_body(
    source: &str,
    ns: &NodeSyntax,
    body: &Range<usize>,
    line: &str,
) -> TextChange {
    let at = body.start + 1;
    let line_end = source[at..].find('\n').map(|len| at + len);
    if let Some(line_end) = line_end
        && is_blank(&source[at..line_end])
    {
        let nl = line_ending_at(source, line_end);
        return insert(
            line_end + 1,
            format!("{}{line}{nl}", child_indent(source, ns)),
        );
    }
    insert(at, format!(" {line}"))
}

/// Puts `line` before the `}` of `body` on a line of its own.
pub(super) fn insert_last_in_body(
    source: &str,
    ns: &NodeSyntax,
    body: &Range<usize>,
    line: &str,
) -> TextChange {
    let close = body.end - 1;
    let indent = child_indent(source, ns);
    let line_break = source[body.start..close].rfind('\n');
    if let Some(found) = line_break
        && is_blank(&source[body.start + found + 1..close])
    {
        let line_break = body.start + found;
        let nl = line_ending_at(source, line_break);
        return insert(line_break + 1, format!("{indent}{line}{nl}"));
    }
    let nl = match line_break {
        Some(found) => line_ending_at(source, body.start + found),
        None => line_ending_near(source, close),
    };
    let base = indent_of(source, ns.span.start);
    insert(close, format!("{nl}{indent}{line}{nl}{base}"))
}

/// Gives a node without a body one that holds `line`.
pub(super) fn create_body(source: &str, ns: &NodeSyntax, line: &str) -> TextChange {
    let nl = line_ending_near(source, ns.header_end);
    let base = indent_of(source, ns.span.start);
    let indent = child_indent(source, ns);
    insert(ns.header_end, format!(" {{{nl}{indent}{line}{nl}{base}}}"))
}

fn insert(at: usize, inserted: String) -> TextChange {
    TextChange {
        range: at..at,
        inserted,
    }
}

fn is_blank(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r'))
}

fn line_ending_at(source: &str, line_break: usize) -> &'static str {
    if source[..line_break].ends_with('\r') {
        "\r\n"
    } else {
        "\n"
    }
}

/// The ending of the line that holds `at`, else of the line before; files may mix both.
fn line_ending_near(source: &str, at: usize) -> &'static str {
    let next = source[at..].find('\n').map(|len| at + len);
    next.or_else(|| source[..at].rfind('\n'))
        .map_or("\n", |line_break| line_ending_at(source, line_break))
}

fn child_indent(source: &str, ns: &NodeSyntax) -> String {
    format!("{}  ", indent_of(source, ns.span.start))
}

fn indent_of(source: &str, at: usize) -> &str {
    let line = source[..at].rfind('\n').map_or(0, |pos| pos + 1);
    let text = &source[line..at];
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

/// Sorts `edits` and adds a space wherever two words would run into each other, as in `$blue` before `rect`.
pub(super) fn keep_tokens_apart(source: &str, edits: &mut [TextChange]) {
    edits.sort_by_key(|edit| (edit.range.start, edit.range.end));
    let mut done = 0usize;
    let mut last: Option<char> = None;
    for at in 0..edits.len() {
        let next_start = edits
            .get(at + 1)
            .map_or(source.len(), |next| next.range.start);
        let edit = &mut edits[at];
        // Overlapping edits are refused later, where they are applied.
        last = source
            .get(done..edit.range.start)
            .and_then(|kept| kept.chars().next_back())
            .or(last);
        done = edit.range.end;
        if runs_together(last, edit.inserted.chars().next()) {
            edit.inserted.insert(0, ' ');
        }
        last = edit.inserted.chars().next_back().or(last);
        let next = source
            .get(done..next_start)
            .and_then(|kept| kept.chars().next());
        if runs_together(last, next) {
            edit.inserted.push(' ');
            last = Some(' ');
        }
    }
}

fn runs_together(left: Option<char>, right: Option<char>) -> bool {
    let in_word = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
    // The alpha of `$blue/20%` runs up to the next blank.
    left.is_some_and(|ch| in_word(ch) || ch == '%') && right.is_some_and(in_word)
}
