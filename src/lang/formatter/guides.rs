use std::fmt::Write as _;

use crate::ir::{GuideFrom, GuideKind, LayoutGuide, Ruler};

use super::{escape_str, fmt_f32, format_color, push_indent};

/// Says only what a new guide of this kind does not have.
pub(super) fn format_layout_guide(out: &mut String, own: &LayoutGuide, indent: usize) {
    push_indent(out, indent);
    let kind = match own.kind {
        GuideKind::Columns => "columns",
        GuideKind::Rows => "rows",
        GuideKind::Grid => "grid",
    };
    let _ = write!(out, "layout-guide {kind}");
    let new = LayoutGuide::new(own.kind);
    let from = GuideFrom::WORDS.iter().find(|(from, ..)| *from == own.from);
    if let Some((_, word, _)) = from.filter(|_| own.from != new.from) {
        let _ = write!(out, " from={word}");
    }
    if own.count != new.count {
        let _ = match own.count {
            Some(count) => write!(out, " count={count}"),
            None => write!(out, " count=auto"),
        };
    }
    for (word, value, usual) in [
        (own.offset_word(), own.offset, new.offset),
        ("size", own.size, new.size),
        ("gutter", own.gutter, new.gutter),
    ] {
        if value != usual {
            let _ = write!(out, " {word}={}", fmt_f32(value));
        }
    }
    if own.color != new.color {
        let _ = write!(out, " color={}", format_color(own.color));
    }
    if !own.visible {
        out.push_str(" visible=false");
    }
    for (word, token) in &own.tokens {
        let word = if word == "offset" {
            own.offset_word()
        } else {
            word
        };
        let _ = write!(out, " {word}-token=\"{}\"", escape_str(token));
    }
    out.push('\n');
}

pub(super) fn format_ruler(out: &mut String, own: Ruler, indent: usize) {
    push_indent(out, indent);
    let (axis, at) = match own {
        Ruler::X(at) => ("x", at),
        Ruler::Y(at) => ("y", at),
    };
    let _ = writeln!(out, "ruler {axis}={}", fmt_f32(at));
}
