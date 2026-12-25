use std::borrow::Cow;
use std::collections::BTreeMap;

use tiny_skia::FillRule;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BooleanOp, CapabilityDiagnostic, MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::limits::MAX_AST_DEPTH;
use crate::raster::boolean_operands::operand;
use crate::raster::display_list::record_boolean::{lacks_outline, missing_operand};
use crate::raster::display_list::record_scene::{
    EMPTY_OUTLINE_MASK, MISSING_MASK_OUTLINE, NESTED_OUTLINE_MASK, STROKED_MASK_IGNORED,
    drawn_mask, effective_mask_kind, is_blank_mask,
};
use crate::raster::{
    build_node_path, covers_masked_siblings, rasterize_boolean_mask_coverage, resolve_fill_rule,
    resolve_occurrence_box,
};

use super::paths::emit_geometry_element;
use super::xml_util::{BudgetedStringBuf, emit_masked_rect, fmt_f32, write_indent, write_tag};
use super::{BooleanMaskResult, BooleanOperand, SvgExportContext};

impl<'a> SvgExportContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_sibling_mask(
        &mut self,
        (mask_occ, mask_src): (&OccurrenceId, &NodeId),
        siblings: &[(OccurrenceId, NodeId)],
        mask_node: &NodeRecord,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
    ) -> DesignResult<String> {
        let mask_kind = effective_mask_kind(mask_node, || {
            covers_masked_siblings(
                self.doc,
                self.resolved,
                siblings,
                parent_world_ts,
                parent_origin,
            )
        });
        let id = self.alloc_id("mask");
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        let mask_type = match mask_kind {
            MaskKind::Vector if !mask_node.kind.has_single_outline() => {
                let has_outline =
                    match resolve_occurrence(self.doc, self.resolved, mask_occ, mask_src) {
                        Some(mask) => self.emit_mask_outline(
                            &mask,
                            parent_origin,
                            parent_world_ts,
                            crop_shift,
                            &mut inner,
                            3,
                        )?,
                        None => false,
                    };
                if !has_outline {
                    self.note_mask_outline(EMPTY_OUTLINE_MASK, mask_node);
                }
                "alpha"
            }
            MaskKind::Vector => {
                if drawn_mask(mask_node).is_some() {
                    self.note_mask_outline(STROKED_MASK_IGNORED, mask_node);
                }
                let (ax, ay, w, h) =
                    resolve_occurrence_box(self.resolved, mask_occ, mask_node, parent_origin);
                let transforms = self.resolve_occurrence_transforms(
                    mask_occ,
                    mask_node,
                    ax,
                    ay,
                    w,
                    h,
                    parent_origin,
                    parent_world_ts,
                    crop_shift,
                    None,
                );
                let mut shape_attrs = BTreeMap::new();
                shape_attrs.insert("fill", "#ffffff".to_owned());
                if resolve_fill_rule(mask_node) == FillRule::EvenOdd {
                    shape_attrs.insert("fill-rule", "evenodd".to_owned());
                }
                if let Some(ts) = transforms.svg_transform {
                    shape_attrs.insert("transform", ts);
                }
                let mask = resolve_occurrence(self.doc, self.resolved, mask_occ, mask_src);
                let has_children = mask.is_some_and(|mask| !mask.children.is_empty());
                if !is_blank_mask(mask_node, has_children) {
                    emit_geometry_element(mask_node, w, h, shape_attrs, &mut inner, 3)?;
                }
                "alpha"
            }
            MaskKind::Alpha | MaskKind::Luminance => {
                if mask_node.opacity > 0.0 {
                    self.emit_occurrence(
                        mask_occ,
                        mask_src,
                        parent_origin,
                        parent_world_ts,
                        crop_shift,
                        None,
                        &mut inner,
                        3,
                    )?;
                }
                if mask_kind == MaskKind::Luminance {
                    self.report_luminance_mask((mask_occ, mask_src), mask_node);
                    "luminance"
                } else {
                    "alpha"
                }
            }
        };

        let (final_type, final_inner) = if inner.is_empty() {
            // Non-empty black luminance rect keeps usvg from discarding an empty mask.
            let mut empty_inner = BudgetedStringBuf::new(self.budget)?;
            let mut r_attrs = BTreeMap::new();
            r_attrs.insert("fill", "#000000".to_owned());
            r_attrs.insert("height", "1".to_owned());
            r_attrs.insert("width", "1".to_owned());
            r_attrs.insert("x", "0".to_owned());
            r_attrs.insert("y", "0".to_owned());
            write_indent(&mut empty_inner, 3)?;
            write_tag(&mut empty_inner, "rect", &r_attrs, true)?;
            empty_inner.push('\n')?;
            ("luminance", empty_inner)
        } else {
            (mask_type, inner)
        };

        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("style", format!("mask-type:{final_type}"));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(final_inner.as_str())?;
        self.defs.push_str("    </mask>\n")?;
        Ok(id)
    }

    fn note_mask_outline(&mut self, (code, message): (&str, &str), node: &NodeRecord) {
        self.report(code, message.to_owned(), node);
    }

    pub(super) fn report(&mut self, code: &str, message: String, node: &NodeRecord) {
        self.push_diagnostic_dedup(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message,
        });
    }

    /// Reports the operands of a Boolean, and of those within it, that have no path.
    pub(super) fn report_missing_operands(&mut self, occ: &ResolvedOccurrence<'_>, depth: usize) {
        if depth > MAX_AST_DEPTH {
            return;
        }
        for (child_occ, child_src) in &occ.children {
            let child = resolve_occurrence(self.doc, self.resolved, child_occ, child_src);
            let Some(child) = child.filter(|c| c.node.visible && c.node.opacity > 0.0) else {
                continue;
            };
            if child.node.kind == NodeKind::BooleanOperation {
                self.report_missing_operands(&child, depth + 1);
            } else if lacks_outline(&child.node) {
                let (code, message) = missing_operand(&occ.node);
                self.report(code, message, &child.node);
            }
        }
    }

    /// Fills the outline of the node, or those of all children of a group; false if there is none.
    fn emit_mask_outline(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<bool> {
        let node = occ.node.as_ref();
        let (x, y, w, h) = resolve_occurrence_box(self.resolved, &occ.occ_id, node, parent_origin);
        let transforms = self.resolve_occurrence_transforms(
            &occ.occ_id,
            node,
            x,
            y,
            w,
            h,
            parent_origin,
            parent_world_ts,
            crop_shift,
            None,
        );
        if node.kind != NodeKind::Group {
            if node.kind == NodeKind::BooleanOperation {
                self.report_missing_operands(occ, 0);
            }
            let has_outline = self.emit_boolean_operand_in_color(
                occ,
                (x, y),
                transforms.world_ts,
                transforms.svg_transform.as_deref(),
                crop_shift,
                w,
                h,
                "#ffffff",
                out,
                depth,
                0,
            )?;
            if !has_outline {
                self.note_mask_outline(MISSING_MASK_OUTLINE, node);
            }
            return Ok(has_outline);
        }

        let mut inner = BudgetedStringBuf::new(self.budget)?;
        let mut has_outline = false;
        for (child_occ, child_src) in &occ.children {
            let child = resolve_occurrence(self.doc, self.resolved, child_occ, child_src);
            let Some(child) = child.filter(|c| c.node.visible) else {
                continue;
            };
            if child.node.is_mask {
                self.note_mask_outline(NESTED_OUTLINE_MASK, &child.node);
            }
            has_outline |= self.emit_mask_outline(
                &child,
                Some((x, y)),
                Some(transforms.world_ts),
                crop_shift,
                &mut inner,
                depth + 1,
            )?;
        }
        if !has_outline {
            return Ok(false);
        }
        let mut attrs = BTreeMap::new();
        if let Some(ts) = transforms.svg_transform {
            attrs.insert("transform", ts);
        }
        write_indent(out, depth)?;
        write_tag(out, "g", &attrs, false)?;
        out.push('\n')?;
        out.push_str(inner.as_str())?;
        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(true)
    }

    pub(super) fn register_clip_path(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        if !emit_geometry_element(node, w, h, BTreeMap::new(), &mut inner, 3)? {
            return Ok(None);
        }
        let id = self.alloc_id("clip");
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "clipPath", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(inner.as_str())?;
        self.defs.push_str("    </clipPath>\n")?;
        Ok(Some(id))
    }

    pub(super) fn register_path_clip(&mut self, d: &str, is_evenodd: bool) -> DesignResult<String> {
        let id = self.alloc_id("clip");
        let mut c_attrs = BTreeMap::new();
        c_attrs.insert("id", id.clone());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "clipPath", &c_attrs, false)?;
        self.defs.push('\n')?;
        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("d", d.to_owned());
        if is_evenodd {
            p_attrs.insert("clip-rule", "evenodd".to_owned());
        }
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "path", &p_attrs, true)?;
        self.defs.push('\n')?;
        self.defs.push_str("    </clipPath>\n")?;
        Ok(id)
    }

    fn push_luminance_mask(
        &mut self,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        inner: &str,
    ) -> DesignResult<String> {
        let mask_id = self.alloc_id("bool-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(bh));
        m_attrs.insert("id", mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(bw));
        m_attrs.insert("x", fmt_f32(bx));
        m_attrs.insert("y", fmt_f32(by));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(inner)?;
        self.defs.push_str("    </mask>\n")?;
        Ok(mask_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_boolean_operand_in_color(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        operand_world_ts: Transform2D,
        svg_transform: Option<&str>,
        crop_shift: (f32, f32),
        cw: f32,
        ch: f32,
        color: &str,
        out: &mut BudgetedStringBuf<'a>,
        indent_depth: usize,
        bool_depth: usize,
    ) -> DesignResult<bool> {
        let op_node = operand.node.as_ref();
        if op_node.kind == NodeKind::BooleanOperation {
            let Some((sub_mask_id, (sbx, sby, sbw, sbh))) = self.register_boolean_mask(
                operand,
                abs_origin,
                operand_world_ts,
                crop_shift,
                cw,
                ch,
                bool_depth + 1,
            )?
            else {
                return Ok(false);
            };
            if let Some(t) = svg_transform {
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("transform", t.to_owned());
                write_indent(out, indent_depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
            }
            let rect_depth = if svg_transform.is_some() {
                indent_depth + 1
            } else {
                indent_depth
            };
            emit_masked_rect(out, rect_depth, sbx, sby, sbw, sbh, color, &sub_mask_id)?;
            if svg_transform.is_some() {
                write_indent(out, indent_depth)?;
                out.push_str("</g>\n")?;
            }
            return Ok(true);
        }

        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", color.to_owned());
        if resolve_fill_rule(op_node) == FillRule::EvenOdd {
            shape_attrs.insert("fill-rule", "evenodd".to_owned());
        }
        if let Some(ts) = svg_transform {
            shape_attrs.insert("transform", ts.to_owned());
        }
        emit_geometry_element(op_node, cw, ch, shape_attrs, out, indent_depth)
    }

    #[allow(clippy::too_many_arguments)]
    fn register_operand_mask(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        operand_world_ts: Transform2D,
        svg_transform: Option<&str>,
        crop_shift: (f32, f32),
        cw: f32,
        ch: f32,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        bool_depth: usize,
    ) -> DesignResult<Option<String>> {
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        if !self.emit_boolean_operand_in_color(
            operand,
            abs_origin,
            operand_world_ts,
            svg_transform,
            crop_shift,
            cw,
            ch,
            "#ffffff",
            &mut inner,
            3,
            bool_depth,
        )? {
            return Ok(None);
        }
        Ok(Some(self.push_luminance_mask(
            bx,
            by,
            bw,
            bh,
            inner.as_str(),
        )?))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_boolean_mask(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
        w: f32,
        h: f32,
        bool_depth: usize,
    ) -> DesignResult<Option<BooleanMaskResult>> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let eval_cost = self.estimate_boolean_eval_cost(occ, bool_depth)?;
        if eval_cost == 0 {
            return Ok(None);
        }
        if eval_cost > 16 {
            let bounds = self.compute_boolean_local_bounds(
                occ,
                abs_origin,
                parent_world_ts,
                crop_shift,
                w,
                h,
                bool_depth,
            )?;
            let (bx, by, bw, bh) = bounds;
            let Some((px_w, px_h, cov, mask_res)) = rasterize_boolean_mask_coverage(
                self.doc,
                self.resolved,
                occ,
                abs_origin,
                bounds,
                self.budget,
            )?
            else {
                return Ok(None);
            };
            self.report_shrunk_mask(&occ.node, [bw, bh], [px_w, px_h]);
            let cell_w = bw.max(1.0) / (px_w as f32);
            let cell_h = bh.max(1.0) / (px_h as f32);
            let row_w = px_w as usize;
            let row_h = px_h as usize;
            let mut inner = BudgetedStringBuf::new(self.budget)?;
            let mut y = 0usize;
            while y < row_h {
                let row = &cov[y * row_w..(y + 1) * row_w];
                let mut y_end = y + 1;
                while y_end < row_h && &cov[y_end * row_w..(y_end + 1) * row_w] == row {
                    y_end += 1;
                }
                let mut x = 0usize;
                while x < row_w {
                    let c = row[x];
                    if c == 0 {
                        x += 1;
                        continue;
                    }
                    let mut x_end = x + 1;
                    while x_end < row_w && row[x_end] == c {
                        x_end += 1;
                    }
                    let mut rect_attrs = BTreeMap::new();
                    let fill = if c == 255 {
                        "#ffffff".to_owned()
                    } else {
                        format!("rgb({c},{c},{c})")
                    };
                    rect_attrs.insert("fill", fill);
                    rect_attrs.insert("height", fmt_f32(((y_end - y) as f32) * cell_h));
                    rect_attrs.insert("width", fmt_f32(((x_end - x) as f32) * cell_w));
                    rect_attrs.insert("x", fmt_f32(bx + (x as f32) * cell_w));
                    rect_attrs.insert("y", fmt_f32(by + (y as f32) * cell_h));
                    write_indent(&mut inner, 3)?;
                    write_tag(&mut inner, "rect", &rect_attrs, true)?;
                    inner.push('\n')?;
                    x = x_end;
                }
                y = y_end;
            }
            drop(cov);
            drop(mask_res);
            let mask_id = self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?;
            return Ok(Some((mask_id, bounds)));
        }
        let mut operands: Vec<BooleanOperand<'a>> = Vec::new();
        for (child_occ_id, child_src_id) in &occ.children {
            let Some(mut child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw, ch) = resolve_occurrence_box(
                self.resolved,
                &child_occ.occ_id,
                child_node,
                Some(abs_origin),
            );
            let _ = build_node_path(child_node, cw, ch)?;
            let child_ts = self.resolve_occurrence_transforms(
                &child_occ.occ_id,
                child_node,
                cx,
                cy,
                cw,
                ch,
                Some(abs_origin),
                Some(parent_world_ts),
                crop_shift,
                None,
            );
            let (operand, problem) = operand(child_node, [cw, ch], self.budget)?;
            if let Some(problem) = problem {
                self.note_approximate_boolean(child_node, problem);
            }
            let area = match operand {
                Cow::Owned(area) => Some(area),
                Cow::Borrowed(_) => None,
            };
            if let Some(area) = area {
                child_occ.node = Cow::Owned(area);
            }
            operands.push((
                child_occ,
                (cx, cy),
                child_ts.world_ts,
                child_ts.svg_transform,
                cw,
                ch,
            ));
        }
        if operands.is_empty() {
            return Ok(None);
        }

        let bounds = self.compute_boolean_local_bounds(
            occ,
            abs_origin,
            parent_world_ts,
            crop_shift,
            w,
            h,
            bool_depth,
        )?;
        let (bx, by, bw, bh) = bounds;
        let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);

        match op {
            BooleanOp::Union => {
                let mut inner = BudgetedStringBuf::new(self.budget)?;
                let mut emitted = false;
                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands {
                    if self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        "#ffffff",
                        &mut inner,
                        3,
                        bool_depth,
                    )? {
                        emitted = true;
                    }
                }
                if !emitted {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?,
                    bounds,
                )))
            }
            BooleanOp::Subtract => {
                let mut inner = BudgetedStringBuf::new(self.budget)?;
                let mut has_base = false;
                for (i, (child_occ, child_abs, child_wt, child_svg_ts, cw, ch)) in
                    operands.iter().enumerate()
                {
                    let color = if i == 0 { "#ffffff" } else { "#000000" };
                    if self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        color,
                        &mut inner,
                        3,
                        bool_depth,
                    )? && i == 0
                    {
                        has_base = true;
                    }
                }
                if !has_base {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?,
                    bounds,
                )))
            }
            BooleanOp::Intersect => {
                let (ref first_occ, first_abs, first_wt, ref first_svg_ts, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ,
                    first_abs,
                    first_wt,
                    first_svg_ts.as_deref(),
                    crop_shift,
                    fcw,
                    fch,
                    bx,
                    by,
                    bw,
                    bh,
                    bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands[1..] {
                    let mut op_inner = BudgetedStringBuf::new(self.budget)?;
                    if !self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        "#ffffff",
                        &mut op_inner,
                        4,
                        bool_depth,
                    )? {
                        return Ok(None);
                    }
                    let mut inner = BudgetedStringBuf::new(self.budget)?;
                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("mask", format!("url(#{acc_mask})"));
                    write_indent(&mut inner, 3)?;
                    write_tag(&mut inner, "g", &g_attrs, false)?;
                    inner.push('\n')?;
                    inner.push_str(op_inner.as_str())?;
                    write_indent(&mut inner, 3)?;
                    inner.push_str("</g>\n")?;
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?;
                }
                Ok(Some((acc_mask, bounds)))
            }
            BooleanOp::Exclude => {
                let (ref first_occ, first_abs, first_wt, ref first_svg_ts, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ,
                    first_abs,
                    first_wt,
                    first_svg_ts.as_deref(),
                    crop_shift,
                    fcw,
                    fch,
                    bx,
                    by,
                    bw,
                    bh,
                    bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands[1..] {
                    let Some(rhs_mask_id) = self.register_operand_mask(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        bx,
                        by,
                        bw,
                        bh,
                        bool_depth,
                    )?
                    else {
                        continue;
                    };

                    let mut a_minus_b_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &acc_mask,
                    )?;
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &rhs_mask_id,
                    )?;
                    let a_minus_b =
                        self.push_luminance_mask(bx, by, bw, bh, a_minus_b_inner.as_str())?;

                    let mut b_minus_a_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &rhs_mask_id,
                    )?;
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &acc_mask,
                    )?;
                    let b_minus_a =
                        self.push_luminance_mask(bx, by, bw, bh, b_minus_a_inner.as_str())?;

                    let mut next_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &a_minus_b)?;
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &b_minus_a)?;
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, next_inner.as_str())?;
                }
                Ok(Some((acc_mask, bounds)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{EmptyAssets, export_svg_with_budget};
    use super::*;
    use crate::ir::{
        AkDesignDocument, BlendMode, ColorRgba, CornerRadii, Paint, PaintKind, ResolvedView, Stroke,
    };
    use crate::limits::RequestMemoryBudget;
    use crate::raster::{RasterOptions, Rasterizer, RenderBackend};
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

    fn node(id: &str, kind: NodeKind, [x, y, w, h]: [f32; 4], children: &[&str]) -> NodeRecord {
        let mut transform = Transform2D::identity();
        (transform.m02, transform.m12) = (x, y);
        NodeRecord {
            id: NodeId::new(id),
            kind,
            transform,
            width: w,
            height: h,
            children: children.iter().map(|c| NodeId::new(*c)).collect(),
            ..NodeRecord::default()
        }
    }

    /// Alpha at `points` of a red square behind the outline mask `mask`, the SVG, and the codes of both.
    fn masked_by(
        mut mask: NodeRecord,
        outlines: Vec<NodeRecord>,
        points: &[(usize, usize)],
    ) -> (Vec<u8>, String, [Vec<String>; 2]) {
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
        let mut content = node("red", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
        content.fills = vec![red()];
        let size = [0.0, 0.0, 40.0, 40.0];
        let root = node("root", NodeKind::Frame, size, &["mask", "red"]);
        let nodes = [root, mask, content].into_iter().chain(outlines);
        let doc = AkDesignDocument {
            nodes: nodes.map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        };
        let (resolved, id) = (ResolvedView::default(), NodeId::new("root"));
        let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
        let opts = RasterOptions {
            backend: RenderBackend::Cpu,
            ..RasterOptions::default()
        };
        let png = Rasterizer::new(&doc, &resolved, &EmptyAssets, &shaper, &icons)
            .render_node(&id, &opts)
            .unwrap();
        let budget = RequestMemoryBudget::default();
        let svg =
            export_svg_with_budget(&doc, &id, &resolved, &EmptyAssets, &shaper, &icons, &budget)
                .unwrap();
        let width = png.image.width as usize;
        let alphas = points
            .iter()
            .map(|(x, y)| png.image.pixels[(y * width + x) * 4 + 3])
            .collect();
        let codes = [png.diagnostics, svg.diagnostics]
            .map(|diags| diags.into_iter().map(|d| d.code).collect::<Vec<_>>());
        (alphas, svg.svg, codes)
    }

    fn red() -> Paint {
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                token_ref: None,
            },
        }
    }

    #[test]
    fn a_group_outline_mask_is_the_union_of_its_child_outlines() {
        let mut round = node("round", NodeKind::Rectangle, [0.0, 0.0, 16.0, 40.0], &[]);
        round.corner_radii = CornerRadii {
            top_left: 8.0,
            top_right: 8.0,
            bottom_right: 8.0,
            bottom_left: 8.0,
        };
        let inner = node("inner", NodeKind::Group, [24.0, 0.0, 16.0, 40.0], &["dot"]);
        let dot = node("dot", NodeKind::Ellipse, [0.0, 0.0, 16.0, 16.0], &[]);
        let mut hidden = node("hidden", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
        hidden.visible = false;
        let points = [(8, 20), (0, 0), (20, 20), (32, 8), (24, 0), (32, 30)];
        let children = ["round", "inner", "hidden"];
        let mask = node("mask", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], &children);
        let (alphas, svg, codes) = masked_by(mask, vec![round, inner, dot, hidden], &points);
        assert_eq!(alphas, [255, 0, 0, 255, 0, 0]);
        assert!(
            svg.contains(r#"rx="8""#) && svg.contains("<ellipse"),
            "{svg}"
        );
        assert_eq!(codes, [Vec::<String>::new(), Vec::new()]);
    }

    #[test]
    fn a_group_outline_mask_without_outlines_hides_its_content_and_says_so() {
        let text = node("text", NodeKind::Text, [0.0, 0.0, 40.0, 40.0], &[]);
        let mask = node("mask", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], &["text"]);
        let (alphas, _, codes) = masked_by(mask, vec![text], &[(20, 20)]);
        assert_eq!(alphas, [0]);
        for codes in codes {
            assert_eq!(codes, [MISSING_MASK_OUTLINE.0, EMPTY_OUTLINE_MASK.0]);
        }
    }

    #[test]
    fn a_subtract_outline_mask_keeps_the_ring_and_drops_the_hole() {
        let mut mask = node(
            "mask",
            NodeKind::BooleanOperation,
            [4.0, 4.0, 32.0, 32.0],
            &["outer", "hole"],
        );
        mask.boolean_op = Some(BooleanOp::Subtract);
        let outer = node("outer", NodeKind::Ellipse, [0.0, 0.0, 32.0, 32.0], &[]);
        let hole = node("hole", NodeKind::Ellipse, [8.0, 8.0, 16.0, 16.0], &[]);
        let points = [(8, 20), (32, 20), (20, 8), (20, 20), (5, 5), (1, 20)];
        let (alphas, svg, codes) = masked_by(mask, vec![outer, hole], &points);
        assert_eq!(alphas, [255, 255, 255, 0, 0, 0]);

        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).unwrap();
        let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
        let identity = tiny_skia::Transform::identity();
        resvg::render(&tree, identity, &mut pixmap.as_mut());
        let shown = points.map(|(x, y)| pixmap.pixels()[y * 40 + x].alpha() > 127);
        assert_eq!(shown, [true, true, true, false, false, false], "{svg}");
        assert_eq!(codes, [Vec::<String>::new(), Vec::new()]);
    }

    #[test]
    fn what_the_svg_leaves_out_of_texts_and_booleans_is_reported() {
        let size = [0.0, 0.0, 40.0, 40.0];
        let mut text = node("text", NodeKind::Text, size, &[]);
        let mut boolean = node("bool", NodeKind::BooleanOperation, size, &["text", "outer"]);
        boolean.boolean_op = Some(BooleanOp::Union);
        let outer = node("outer", NodeKind::Ellipse, size, &[]);
        let (_, _, [_, codes]) = masked_by(
            node("mask", NodeKind::Group, size, &["bool"]),
            vec![boolean, text.clone(), outer],
            &[],
        );
        assert_eq!(codes, ["MissingBooleanOperand"]);

        text.strokes = vec![Stroke {
            paint: red(),
            weight: 2.0,
            ..Stroke::default()
        }];
        let root = node("root", NodeKind::Frame, size, &["text"]);
        let doc = AkDesignDocument {
            nodes: [root, text].map(|n| (n.id.clone(), n)).into(),
            ..AkDesignDocument::default()
        };
        let svg = export_svg_with_budget(
            &doc,
            &NodeId::new("root"),
            &ResolvedView::default(),
            &EmptyAssets,
            &CosmicTextShaper::new(),
            &LucideIconResolver::new(),
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        let found = svg
            .diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.node_id.as_deref()));
        assert!(
            found.eq([("UndrawnStroke", Some("text"))]),
            "{:?}",
            svg.diagnostics
        );
    }

    #[test]
    fn outline_masks_on_kinds_without_an_outline_say_so() {
        for kind in [NodeKind::Text, NodeKind::TextPath, NodeKind::Icon] {
            let mask = node("mask", kind, [0.0, 0.0, 40.0, 40.0], &[]);
            let (alphas, _, codes) = masked_by(mask, Vec::new(), &[(20, 20)]);
            assert_eq!(alphas, [0], "{kind:?}");
            for codes in codes {
                let missing = [MISSING_MASK_OUTLINE.0, EMPTY_OUTLINE_MASK.0];
                assert!(
                    codes
                        .iter()
                        .map(String::as_str)
                        .skip_while(|c| *c == "TextPathFallback")
                        .eq(missing),
                    "{codes:?}"
                );
            }
        }
    }
}
