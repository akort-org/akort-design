//! How the language says a stored reference to a colour token.

use std::fmt::Write as _;

use crate::ir::{ColorRgba, authored_ref, split_ref};

use super::{escape_str, format_color, is_valid_ref_name};

/// `$name` or `$name/20%`; `None` if only a quoted reference can say it.
pub(crate) fn color_ref_text(reference: &str) -> Option<String> {
    let (base, _) = split_ref(reference).ok()?;
    is_valid_ref_name(base).then(|| authored_ref(reference))
}

/// The attribute `name` with a colour, a token or both; the token wins where it stands behind the colour.
pub(super) fn write_color_attr(
    out: &mut String,
    name: &str,
    color: Option<ColorRgba>,
    token: Option<&str>,
) {
    if let Some(color) = color {
        let _ = write!(out, " {name}={}", format_color(color));
    }
    let Some(token) = token else { return };
    let _ = match color_ref_text(token) {
        Some(reference) => write!(out, " {name}={reference}"),
        None => write!(out, " {name}-token=\"{}\"", escape_str(token)),
    };
}
