#![forbid(unsafe_code)]

mod alpha_and_strokes;
#[path = "../support/gradient_angle.rs"]
mod angled;
#[allow(dead_code)]
#[path = "../support/boolean_scaling.rs"]
mod boolean_cases;
mod boolean_scaling;
mod budgets_limits;
mod common;
mod display_list_parity;
mod effects_masks;
mod figma_bytes;
mod gradient_angle;
mod gradients_blends;
mod line_and_crop;
mod paint_order;
mod pixel_diff;
mod progressive_blur;
mod regressions_a;
mod regressions_b;
mod shapes_paints;
mod stored_text;
mod surface_ceil;
mod svg_export;
mod svg_icons;
mod tent_shadows;
mod text_paint;
mod text_shaping;
