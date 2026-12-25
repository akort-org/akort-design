use std::fmt::Write as _;

use crate::ir::{EXPORT_OPTIONS, EXPORT_UNSET, ExportPreset, ExportSize, ExportValue, export_word};

use super::{escape_str, fmt_f32, push_indent};

pub(super) fn format_export_preset(out: &mut String, preset: &ExportPreset, indent: usize) {
    push_indent(out, indent);
    write_export_preset(out, preset);
    out.push('\n');
}

pub(super) fn write_export_preset(out: &mut String, preset: &ExportPreset) {
    let _ = write!(out, "export {}", export_word(&preset.format));
    let _ = match preset.size.map(ExportSize::parts) {
        Some((_, size, value)) => write!(out, " {size}={}", fmt_f32(value)),
        None => write!(out, " scale={EXPORT_UNSET}"),
    };
    let _ = match preset.suffix.as_deref() {
        Some("") => Ok(()),
        Some(suffix) => write!(out, " suffix=\"{}\"", escape_str(suffix)),
        None => write!(out, " suffix={EXPORT_UNSET}"),
    };
    for option in &EXPORT_OPTIONS {
        let Some(value) = preset.options.get(option.wire) else {
            continue;
        };
        let _ = write!(out, " {}=", option.name);
        let _ = match value {
            ExportValue::Bool(value) => write!(out, "{value}"),
            ExportValue::Int(value) => write!(out, "{value}"),
            ExportValue::Float(value) => write!(out, "{}", fmt_f32(*value)),
            ExportValue::Word(value) => write!(out, "{}", export_word(value)),
            ExportValue::Ratio(numerator, denominator) => {
                write!(out, "[{numerator}, {denominator}]")
            }
            ExportValue::Unset => write!(out, "{EXPORT_UNSET}"),
        };
    }
}
