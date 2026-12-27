use std::fmt::Write as _;

use crate::ir::StrokeLook;

use super::{fmt_f32, push_indent};

pub(super) fn format_stroke_look(out: &mut String, look: &StrokeLook, indent: usize) {
    if let Some(own) = &look.dynamic {
        push_indent(out, indent);
        let [frequency, wiggle, smoothen] = [own.frequency, own.wiggle, own.smoothen].map(fmt_f32);
        let _ = write!(
            out,
            "dynamic-stroke frequency={frequency} wiggle={wiggle} smoothen={smoothen}"
        );
        if let Some(seed) = look.stroke_seed {
            let _ = write!(out, " seed={seed}");
        }
        out.push('\n');
    } else if let Some(seed) = look.stroke_seed {
        push_indent(out, indent);
        let _ = writeln!(out, "stroke-seed {seed}");
    }
    for point in &look.width_points {
        push_indent(out, indent);
        let [position, ascent, descent] =
            [point.position, point.ascent, point.descent].map(fmt_f32);
        let _ = write!(
            out,
            "width-point {position} ascent={ascent} descent={descent}"
        );
        if point.segment != 0 {
            let _ = write!(out, " segment={}", point.segment);
        }
        out.push('\n');
    }
}
