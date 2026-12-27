use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{CapabilityDiagnostic, ColorRgba, EffectKind, NodeRecord};
use crate::raster::display_list::record_scene::{has_round_outline, painted_spread};

use super::SvgExportContext;
use super::strokes::stroke_outer_pad;
use super::xml_util::{BudgetedStringBuf, color_hex_rgb, fmt_f32, write_tag};

impl<'a> SvgExportContext<'a> {
    pub(super) fn register_boolean_layer_blur_filter(
        &mut self,
        node: &NodeRecord,
        bounds: (f32, f32, f32, f32),
    ) -> DesignResult<Option<String>> {
        let mut primitives = BudgetedStringBuf::new(self.budget)?;
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut blur_pad = 0.0_f32;
        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut blur_pad,
        )?;
        if primitives.is_empty() {
            return Ok(None);
        }

        let (bx, by, bw, bh) = bounds;
        let mut min_x = bx;
        let mut min_y = by;
        let mut max_x = bx + bw;
        let mut max_y = by + bh;

        let width_scale = node
            .stroke_look
            .as_deref()
            .map_or(1.0, crate::ir::StrokeLook::max_width_scale);
        let wave_wiggle = crate::raster::paint::active_wave_wiggle(node.stroke_look.as_deref());
        let max_stroke_pad = node
            .strokes
            .iter()
            .filter(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
            .map(|s| stroke_outer_pad(s, width_scale, wave_wiggle))
            .filter(|pad| pad.is_finite())
            .fold(0.0_f32, f32::max);
        if max_stroke_pad > 0.0 {
            min_x -= max_stroke_pad;
            min_y -= max_stroke_pad;
            max_x += max_stroke_pad;
            max_y += max_stroke_pad;
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::DropShadow {
                offset_x,
                offset_y,
                radius,
                spread,
                ..
            } = &effect.kind
            {
                let ds_pad = (radius * 1.5).max(0.0) + spread.abs() + 4.0;
                if offset_x.is_finite() && offset_y.is_finite() && ds_pad.is_finite() {
                    min_x = min_x.min(bx + offset_x - ds_pad);
                    min_y = min_y.min(by + offset_y - ds_pad);
                    max_x = max_x.max(bx + bw + offset_x + ds_pad);
                    max_y = max_y.max(by + bh + offset_y + ds_pad);
                }
            }
        }

        let total_blur_pad = node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match &e.kind {
                EffectKind::LayerBlur { radius } => {
                    let pad = (radius * 1.5).max(0.0) + 4.0;
                    pad.is_finite().then_some(pad)
                }
                _ => None,
            })
            .sum::<f32>()
            .max(blur_pad);
        min_x -= total_blur_pad;
        min_y -= total_blur_pad;
        max_x += total_blur_pad;
        max_y += total_blur_pad;

        let id = self.alloc_id("filter");
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        attrs.insert("height", fmt_f32((max_y - min_y).max(1.0)));
        attrs.insert("id", id.clone());
        attrs.insert("width", fmt_f32((max_x - min_x).max(1.0)));
        attrs.insert("x", fmt_f32(min_x));
        attrs.insert("y", fmt_f32(min_y));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(primitives.as_str())?;
        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    fn finish_effects_filter(
        &mut self,
        primitives: &BudgetedStringBuf<'_>,
        max_pad: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if primitives.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("filter");
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("id", id.clone());
        if max_pad > 0.0 {
            let min_dim = w.min(h).max(1.0);
            let pct = ((max_pad / min_dim) * 100.0).ceil().clamp(10.0, 2000.0);
            attrs.insert("height", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("width", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("x", format!("-{}%", fmt_f32(pct)));
            attrs.insert("y", format!("-{}%", fmt_f32(pct)));
        }
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(primitives.as_str())?;
        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    /// SVG can only grow a shadow by a rectangle, unlike the PNG renderers.
    fn report_square_spread(&mut self, node: &NodeRecord) {
        let grows = |spread: f32| painted_spread(node, spread).abs() > 1e-4;
        let is_spread =
            node.effects
                .iter()
                .filter(|e| e.visible)
                .any(|e| match e.kind {
                    EffectKind::DropShadow { spread, .. }
                    | EffectKind::InnerShadow { spread, .. } => grows(spread),
                    _ => false,
                });
        if is_spread && has_round_outline(node) {
            self.push_diagnostic_dedup(CapabilityDiagnostic {
                code: "SvgShadowSpreadSquareCorners".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: "the spread of a round shape's shadow has square corners in SVG"
                    .to_owned(),
            });
        }
    }

    pub(super) fn register_effects_filter(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        self.report_square_spread(node);
        let mut primitives = BudgetedStringBuf::new(self.budget)?;
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut shadow_pad = 0.0_f32;
        let mut blur_pad = 0.0_f32;

        // Apply inner shadows before drop shadows so inner shadows clip to the node silhouette only.
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = &effect.kind
            {
                let spread = painted_spread(node, *spread);
                let i = step_idx;
                step_idx += 1;

                let off_id = format!("is_off_{i}");
                let mut off_attrs = BTreeMap::new();
                off_attrs.insert("dx", fmt_f32(*offset_x));
                off_attrs.insert("dy", fmt_f32(*offset_y));
                off_attrs.insert("in", cur_in.clone());
                off_attrs.insert("result", off_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feOffset", &off_attrs, true)?;
                primitives.push('\n')?;

                let bg_id = format!("is_bg_{i}");
                let mut bg_attrs = BTreeMap::new();
                bg_attrs.insert("flood-color", "#000000".to_owned());
                bg_attrs.insert("flood-opacity", "1".to_owned());
                bg_attrs.insert("result", bg_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feFlood", &bg_attrs, true)?;
                primitives.push('\n')?;

                let inv_id = format!("is_inv_{i}");
                let mut inv_attrs = BTreeMap::new();
                inv_attrs.insert("in", bg_id);
                inv_attrs.insert("in2", off_id);
                inv_attrs.insert("operator", "out".to_owned());
                inv_attrs.insert("result", inv_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &inv_attrs, true)?;
                primitives.push('\n')?;

                let blur_in = if spread.abs() > 1e-4 {
                    let spread_id = format!("is_spread_{i}");
                    let mut sp_attrs = BTreeMap::new();
                    sp_attrs.insert("in", inv_id);
                    sp_attrs.insert(
                        "operator",
                        if spread > 0.0 {
                            "dilate".to_owned()
                        } else {
                            "erode".to_owned()
                        },
                    );
                    sp_attrs.insert("radius", fmt_f32(spread.abs()));
                    sp_attrs.insert("result", spread_id.clone());
                    primitives.push_str("      ")?;
                    write_tag(&mut primitives, "feMorphology", &sp_attrs, true)?;
                    primitives.push('\n')?;
                    spread_id
                } else {
                    inv_id
                };

                let blur_id = format!("is_blur_{i}");
                let mut blur_attrs = BTreeMap::new();
                blur_attrs.insert("in", blur_in);
                blur_attrs.insert("result", blur_id.clone());
                blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feGaussianBlur", &blur_attrs, true)?;
                primitives.push('\n')?;

                let col_id = format!("is_col_{i}");
                let mut col_attrs = BTreeMap::new();
                col_attrs.insert("flood-color", color_hex_rgb(*color));
                col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
                col_attrs.insert("result", col_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feFlood", &col_attrs, true)?;
                primitives.push('\n')?;

                let tinted_id = format!("is_tinted_{i}");
                let mut tint_attrs = BTreeMap::new();
                tint_attrs.insert("in", col_id);
                tint_attrs.insert("in2", blur_id);
                tint_attrs.insert("operator", "in".to_owned());
                tint_attrs.insert("result", tinted_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &tint_attrs, true)?;
                primitives.push('\n')?;

                let out_id = format!("is_out_{i}");
                let mut out_attrs = BTreeMap::new();
                out_attrs.insert("in", tinted_id);
                out_attrs.insert("in2", cur_in);
                out_attrs.insert("operator", "atop".to_owned());
                out_attrs.insert("result", out_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &out_attrs, true)?;
                primitives.push('\n')?;

                let pad = offset_x.abs().max(offset_y.abs())
                    + (radius * 1.5).max(0.0)
                    + spread.abs()
                    + 4.0;
                if pad.is_finite() {
                    shadow_pad = shadow_pad.max(pad);
                }

                cur_in = out_id;
            }
        }

        let drop_shadows: Vec<DropShadowParams> = node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match &e.kind {
                EffectKind::DropShadow {
                    color,
                    offset_x,
                    offset_y,
                    radius,
                    spread,
                    show_shadow_behind_node,
                } => Some(DropShadowParams {
                    color: *color,
                    offset_x: *offset_x,
                    offset_y: *offset_y,
                    radius: *radius,
                    spread: painted_spread(node, *spread),
                    show_shadow_behind_node: *show_shadow_behind_node,
                }),
                _ => None,
            })
            .collect();

        if drop_shadows.len() == 1
            && drop_shadows[0].spread.abs() <= 1e-4
            && drop_shadows[0].show_shadow_behind_node
        {
            let ds = &drop_shadows[0];
            let i = step_idx;
            step_idx += 1;
            let out_id = format!("ds_out_{i}");
            let mut attrs = BTreeMap::new();
            attrs.insert("dx", fmt_f32(ds.offset_x));
            attrs.insert("dy", fmt_f32(ds.offset_y));
            attrs.insert("flood-color", color_hex_rgb(ds.color));
            attrs.insert("flood-opacity", fmt_f32(ds.color.a.clamp(0.0, 1.0)));
            attrs.insert("in", cur_in);
            attrs.insert("result", out_id.clone());
            attrs.insert("stdDeviation", fmt_f32((ds.radius * 0.5).max(0.0)));
            primitives.push_str("      ")?;
            write_tag(&mut primitives, "feDropShadow", &attrs, true)?;
            primitives.push('\n')?;
            cur_in = out_id;
            let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                + (ds.radius * 1.5).max(0.0)
                + ds.spread.abs()
                + 4.0;
            if pad.is_finite() {
                shadow_pad = shadow_pad.max(pad);
            }
        } else if !drop_shadows.is_empty() {
            let base_in = cur_in;
            let mut shadow_results = Vec::with_capacity(drop_shadows.len());
            for ds in &drop_shadows {
                let i = step_idx;
                step_idx += 1;
                let prefix = format!("ds_{i}_");
                let out_id = format!("ds_out_{i}");
                append_drop_shadow_primitives(
                    &mut primitives,
                    &base_in,
                    &prefix,
                    Some(&out_id),
                    ds,
                )?;
                shadow_results.push(out_id);
                let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                    + (ds.radius * 1.5).max(0.0)
                    + ds.spread.abs()
                    + 4.0;
                if pad.is_finite() {
                    shadow_pad = shadow_pad.max(pad);
                }
            }
            let merge_idx = step_idx;
            step_idx += 1;
            let merge_id = format!("ds_merge_{merge_idx}");
            let mut m_attrs = BTreeMap::new();
            m_attrs.insert("result", merge_id.clone());
            primitives.push_str("      ")?;
            write_tag(&mut primitives, "feMerge", &m_attrs, false)?;
            primitives.push('\n')?;
            for sh_id in shadow_results {
                let mut mn_attrs = BTreeMap::new();
                mn_attrs.insert("in", sh_id);
                primitives.push_str("        ")?;
                write_tag(&mut primitives, "feMergeNode", &mn_attrs, true)?;
                primitives.push('\n')?;
            }
            let mut base_mn_attrs = BTreeMap::new();
            base_mn_attrs.insert("in", base_in);
            primitives.push_str("        ")?;
            write_tag(&mut primitives, "feMergeNode", &base_mn_attrs, true)?;
            primitives.push('\n')?;
            primitives.push_str("      </feMerge>\n")?;
            cur_in = merge_id;
        }

        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut blur_pad,
        )?;

        self.finish_effects_filter(&primitives, shadow_pad + blur_pad, w, h)
    }

    pub(super) fn register_boolean_inner_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        color: ColorRgba,
        offset: (f32, f32),
        radius_spread: (f32, f32),
    ) -> DesignResult<String> {
        let (bx, by, bw, bh) = bounds;
        let (offset_x, offset_y) = offset;
        let (radius, spread) = radius_spread;
        let pad = offset_x.abs().max(offset_y.abs()) + (radius * 1.5).max(0.0) + spread.abs() + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-is-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;

        let mut off_attrs = BTreeMap::new();
        off_attrs.insert("dx", fmt_f32(offset_x));
        off_attrs.insert("dy", fmt_f32(offset_y));
        off_attrs.insert("in", "SourceAlpha".to_owned());
        off_attrs.insert("result", "off".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feOffset", &off_attrs, true)?;
        f_prims.push('\n')?;

        let mut bg_attrs = BTreeMap::new();
        bg_attrs.insert("flood-color", "#000000".to_owned());
        bg_attrs.insert("flood-opacity", "1".to_owned());
        bg_attrs.insert("result", "bg".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &bg_attrs, true)?;
        f_prims.push('\n')?;

        let mut inv_attrs = BTreeMap::new();
        inv_attrs.insert("in", "bg".to_owned());
        inv_attrs.insert("in2", "off".to_owned());
        inv_attrs.insert("operator", "out".to_owned());
        inv_attrs.insert("result", "inv".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &inv_attrs, true)?;
        f_prims.push('\n')?;

        let blur_in = if spread.abs() > 1e-4 {
            let mut sp_attrs = BTreeMap::new();
            sp_attrs.insert("in", "inv".to_owned());
            sp_attrs.insert(
                "operator",
                if spread > 0.0 {
                    "dilate".to_owned()
                } else {
                    "erode".to_owned()
                },
            );
            sp_attrs.insert("radius", fmt_f32(spread.abs()));
            sp_attrs.insert("result", "sp".to_owned());
            f_prims.push_str("      ")?;
            write_tag(&mut f_prims, "feMorphology", &sp_attrs, true)?;
            f_prims.push('\n')?;
            "sp"
        } else {
            "inv"
        };

        let mut blur_attrs = BTreeMap::new();
        blur_attrs.insert("in", blur_in.to_owned());
        blur_attrs.insert("result", "blur".to_owned());
        blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feGaussianBlur", &blur_attrs, true)?;
        f_prims.push('\n')?;

        let mut col_attrs = BTreeMap::new();
        col_attrs.insert("flood-color", color_hex_rgb(color));
        col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
        col_attrs.insert("result", "col".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &col_attrs, true)?;
        f_prims.push('\n')?;

        let mut tint_attrs = BTreeMap::new();
        tint_attrs.insert("in", "col".to_owned());
        tint_attrs.insert("in2", "blur".to_owned());
        tint_attrs.insert("operator", "in".to_owned());
        tint_attrs.insert("result", "tinted".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &tint_attrs, true)?;
        f_prims.push('\n')?;

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "tinted".to_owned());
        fin_attrs.insert("in2", "SourceAlpha".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true)?;
        f_prims.push('\n')?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        Ok(filter_id)
    }
}

pub(super) struct DropShadowParams {
    pub(super) color: ColorRgba,
    pub(super) offset_x: f32,
    pub(super) offset_y: f32,
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) show_shadow_behind_node: bool,
}

pub(super) fn append_drop_shadow_primitives(
    primitives: &mut BudgetedStringBuf<'_>,
    in_source: &str,
    prefix: &str,
    final_result: Option<&str>,
    params: &DropShadowParams,
) -> DesignResult<()> {
    let off_id = format!("{prefix}off");
    let mut off_attrs = BTreeMap::new();
    off_attrs.insert("dx", fmt_f32(params.offset_x));
    off_attrs.insert("dy", fmt_f32(params.offset_y));
    off_attrs.insert("in", in_source.to_owned());
    off_attrs.insert("result", off_id.clone());
    primitives.push_str("      ")?;
    write_tag(primitives, "feOffset", &off_attrs, true)?;
    primitives.push('\n')?;

    let blur_in = if params.spread.abs() > 1e-4 {
        let sp_id = format!("{prefix}sp");
        let mut sp_attrs = BTreeMap::new();
        sp_attrs.insert("in", off_id);
        sp_attrs.insert(
            "operator",
            if params.spread > 0.0 {
                "dilate".to_owned()
            } else {
                "erode".to_owned()
            },
        );
        sp_attrs.insert("radius", fmt_f32(params.spread.abs()));
        sp_attrs.insert("result", sp_id.clone());
        primitives.push_str("      ")?;
        write_tag(primitives, "feMorphology", &sp_attrs, true)?;
        primitives.push('\n')?;
        sp_id
    } else {
        off_id
    };

    let blur_id = format!("{prefix}blur");
    let mut blur_attrs = BTreeMap::new();
    blur_attrs.insert("in", blur_in);
    blur_attrs.insert("result", blur_id.clone());
    blur_attrs.insert("stdDeviation", fmt_f32((params.radius * 0.5).max(0.0)));
    primitives.push_str("      ")?;
    write_tag(primitives, "feGaussianBlur", &blur_attrs, true)?;
    primitives.push('\n')?;

    let col_id = format!("{prefix}col");
    let mut col_attrs = BTreeMap::new();
    col_attrs.insert("flood-color", color_hex_rgb(params.color));
    col_attrs.insert("flood-opacity", fmt_f32(params.color.a.clamp(0.0, 1.0)));
    col_attrs.insert("result", col_id.clone());
    primitives.push_str("      ")?;
    write_tag(primitives, "feFlood", &col_attrs, true)?;
    primitives.push('\n')?;

    if !params.show_shadow_behind_node {
        let sh_id = format!("{prefix}sh");
        let mut sh_attrs = BTreeMap::new();
        sh_attrs.insert("in", col_id);
        sh_attrs.insert("in2", blur_id);
        sh_attrs.insert("operator", "in".to_owned());
        sh_attrs.insert("result", sh_id.clone());
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &sh_attrs, true)?;
        primitives.push('\n')?;

        let mut out_attrs = BTreeMap::new();
        out_attrs.insert("in", sh_id);
        out_attrs.insert("in2", in_source.to_owned());
        out_attrs.insert("operator", "out".to_owned());
        if let Some(res) = final_result {
            out_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &out_attrs, true)?;
        primitives.push('\n')?;
    } else {
        let mut in_attrs = BTreeMap::new();
        in_attrs.insert("in", col_id);
        in_attrs.insert("in2", blur_id);
        in_attrs.insert("operator", "in".to_owned());
        if let Some(res) = final_result {
            in_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &in_attrs, true)?;
        primitives.push('\n')?;
    }
    Ok(())
}

fn append_layer_blur_primitives(
    node: &NodeRecord,
    primitives: &mut BudgetedStringBuf<'_>,
    cur_in: &mut String,
    step_idx: &mut usize,
    total_blur_pad: &mut f32,
) -> DesignResult<()> {
    for effect in &node.effects {
        if !effect.visible {
            continue;
        }
        if let EffectKind::LayerBlur { radius } = &effect.kind {
            let i = *step_idx;
            *step_idx += 1;
            let out_id = format!("blur_out_{i}");
            let mut attrs = BTreeMap::new();
            attrs.insert("in", std::mem::take(cur_in));
            attrs.insert("result", out_id.clone());
            attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
            primitives.push_str("      ")?;
            write_tag(primitives, "feGaussianBlur", &attrs, true)?;
            primitives.push('\n')?;
            *cur_in = out_id;
            let pad = (radius * 1.5).max(0.0) + 4.0;
            if pad.is_finite() {
                *total_blur_pad += pad;
            }
        }
    }
    Ok(())
}
