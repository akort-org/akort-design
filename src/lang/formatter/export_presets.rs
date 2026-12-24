use std::fmt::Write as _;

use crate::ir::{EXPORT_OPTIONS, ExportPreset, ExportValue, export_word};

use super::{escape_str, fmt_f32, push_indent};

pub(super) fn format_export_preset(out: &mut String, preset: &ExportPreset, indent: usize) {
    push_indent(out, indent);
    let (_, size, value) = preset.size.parts();
    let format = export_word(&preset.format);
    let _ = write!(out, "export {format} {size}={}", fmt_f32(value));
    if !preset.suffix.is_empty() {
        let _ = write!(out, " suffix=\"{}\"", escape_str(&preset.suffix));
    }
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
        };
    }
    out.push('\n');
}
