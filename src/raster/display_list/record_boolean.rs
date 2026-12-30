use kurbo::Affine;
use tiny_skia::Path;

use crate::error::{DesignError, DesignResult};
use crate::ir::{BooleanOp, NodeId, NodeKind, NodeRecord, OccurrenceId, Transform2D};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d, resolve_occurrence,
};
use crate::raster::boolean_operands::operand;
use crate::raster::boolean_outline::{BooleanShape, outline_of, skia_path};
use crate::raster::geometry::scale_vector_path_for_node;
use crate::raster::transforms::transform2d_to_affine;
use crate::raster::{resolve_fill_rule, resolve_occurrence_box};

use super::record_ctx::RecordContext;
use super::record_fills::{fill_layers, record_path_fills, resolve_layers};
use super::record_scene::{record_drop_shadows, record_inner_shadows, report_limits};
use super::record_strokes::emit_single_stroke;
use super::record_text::text_outline;
use super::{BooleanExpr, BooleanId, EffectSource, PaintCmd, PathFillRule};

enum BuiltExpr {
    Expr(BooleanExpr),
    Empty,
    NoChildren,
}

pub(crate) fn record_boolean_expr(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    children: &[(OccurrenceId, NodeId)],
    world_ts: Transform2D,
    abs_origin: (f32, f32),
) -> DesignResult<Option<BooleanId>> {
    match build_boolean_expr(ctx, node, children, world_ts, abs_origin, 0)? {
        BuiltExpr::Expr(expr) => ctx
            .builder
            .push_boolean_at(expr, [world_ts.m02, world_ts.m12])
            .map(Some),
        BuiltExpr::Empty | BuiltExpr::NoChildren => Ok(None),
    }
}

/// Resolves the closed node-local outline path of a `BooleanOperation` at its drawn scene scale for `GLASS`.
pub(crate) fn boolean_outline_path(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    children: &[(OccurrenceId, NodeId)],
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> DesignResult<Option<(super::PathId, PathFillRule)>> {
    match build_boolean_expr(ctx, node, children, world_ts, abs_origin, 0)? {
        BuiltExpr::Expr(expr) => {
            let bool_id = ctx.builder.push_boolean(expr)?;
            match glass_outline(ctx, bool_id, world_ts) {
                Ok(Some(path)) => Ok(Some((ctx.push_skia_path(&path)?, PathFillRule::NonZero))),
                Ok(None) => {
                    ctx.emit_diag(
                        "GlassEffectApproximated",
                        node.id.as_str(),
                        "glass effect skipped on Boolean whose outline resolved empty".to_owned(),
                    )?;
                    Ok(None)
                }
                Err(problem) => {
                    ctx.emit_diag(
                        "GlassEffectApproximated",
                        node.id.as_str(),
                        format!("glass effect skipped on Boolean whose outline could not be built: {problem}"),
                    )?;
                    Ok(None)
                }
            }
        }
        BuiltExpr::Empty => Ok(None),
        BuiltExpr::NoChildren => {
            let path = match node.vector.as_ref() {
                Some(vector) => ctx
                    .build_vector_path_for_node(&vector.path_commands, node.id.as_str())?
                    .and_then(|p| scale_vector_path_for_node(node, p, w, h)),
                None => None,
            };
            let Some(path) = path else {
                return Ok(None);
            };
            let rule = PathFillRule::from_skia(resolve_fill_rule(node));
            Ok(Some((ctx.push_skia_path(&path)?, rule)))
        }
    }
}

fn build_boolean_expr(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    children: &[(OccurrenceId, NodeId)],
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    depth: usize,
) -> DesignResult<BuiltExpr> {
    let max_depth = ctx.limits.max_ast_depth;
    if depth > max_depth {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: max_depth as u64,
        });
    }
    let op = node.boolean_op.unwrap_or(BooleanOp::Union);
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let mut operands = Vec::with_capacity(children.len());
    let mut saw_operand = false;
    let mut result_empty = false;
    let note_empty = |op: BooleanOp, saw_operand: &mut bool, result_empty: &mut bool| {
        if op == BooleanOp::Intersect || (op == BooleanOp::Subtract && !*saw_operand) {
            *result_empty = true;
        }
        *saw_operand = true;
    };
    for (child_occ, child_src) in children {
        let Some(child) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        let child_node = child.node.as_ref();
        if !child_node.visible || child_node.opacity <= 0.0 {
            continue;
        }
        report_limits(ctx, &child)?;
        let (x, y, w, h) =
            resolve_occurrence_box(resolved, &child.occ_id, child_node, Some(abs_origin));
        let placed = ctx.resolve_occurrence_scene_transform(
            &child.occ_id,
            child_node,
            world_ts,
            Some(abs_origin),
            None,
        );
        let child_ts = operand_transform(ctx, child_node, world_ts, placed, [w, h]);
        if child_node.kind == NodeKind::BooleanOperation {
            match build_boolean_expr(
                ctx,
                child_node,
                &child.children,
                child_ts,
                (x, y),
                depth + 1,
            )? {
                BuiltExpr::Expr(expr) => {
                    operands.push(expr);
                    saw_operand = true;
                }
                BuiltExpr::Empty => note_empty(op, &mut saw_operand, &mut result_empty),
                BuiltExpr::NoChildren => {}
            }
            continue;
        }
        let budget = ctx.budget.clone();
        let outcome = operand(child_node, [w, h], &budget)?;
        for (code, msg) in outcome.diagnostics {
            ctx.emit_diag(code, child_node.id.as_str(), msg)?;
        }
        if let Some(problem) = outcome.problem {
            report_approximate(ctx, child_node, problem)?;
        }
        match outcome.shape.as_node() {
            None => note_empty(op, &mut saw_operand, &mut result_empty),
            Some(operand) => {
                if let Some(path) = operand_path(ctx, &child, operand, w, h)? {
                    operands.push(BooleanExpr::Leaf {
                        path: ctx.push_skia_path(&path)?,
                        fill_rule: PathFillRule::from_skia(resolve_fill_rule(operand)),
                        transform: child_ts,
                    });
                    saw_operand = true;
                } else if lacks_outline(child_node) {
                    let (code, message) = missing_operand(node);
                    ctx.emit_diag(code, child_node.id.as_str(), message)?;
                }
            }
        }
    }
    if !saw_operand {
        return Ok(BuiltExpr::NoChildren);
    }
    if result_empty || operands.is_empty() {
        return Ok(BuiltExpr::Empty);
    }
    Ok(BuiltExpr::Expr(BooleanExpr::Combine {
        op,
        children: operands,
    }))
}

/// Where an operand lies in the scene. Figma combines operands in the space of the Boolean, so only the
/// place of the Boolean is rounded to the f32 of the page, and `placed` counts only if a layout moved the operand.
fn operand_transform(
    ctx: &RecordContext<'_>,
    node: &NodeRecord,
    boolean_ts: Transform2D,
    placed: Transform2D,
    [w, h]: [f32; 2],
) -> Transform2D {
    let local = build_local_transform2d(node.transform.m02, node.transform.m12, w, h, node);
    let exact = compose_transform2d(boolean_ts, local);
    let on_page = ctx.to_page_space(placed);
    let is_rounding = |exact: f32, placed: f32, on_page: f32| {
        // Two sums on the way, each rounded to the grid of f32 at that distance.
        (exact - placed).abs() <= 2.0 * f32::EPSILON * on_page.abs().max(1.0)
    };
    if is_rounding(exact.m02, placed.m02, on_page.m02)
        && is_rounding(exact.m12, placed.m12, on_page.m12)
    {
        exact
    } else {
        placed
    }
}

/// Whether a layer that gives no path shows something all the same.
pub(crate) fn lacks_outline(node: &NodeRecord) -> bool {
    let text = node.text.as_ref();
    let is_blank_text = text.is_some_and(|text| text.content.trim().is_empty());
    !node.kind.has_single_outline() && !is_blank_text
}

/// The code and the message for an operand of `boolean` that has no path; the SVG export emits them too.
pub(crate) fn missing_operand(boolean: &NodeRecord) -> (&'static str, String) {
    let message = format!(
        "this layer has no supported outline and is left out of the Boolean `{}`",
        boolean.id.as_str()
    );
    ("MissingBooleanOperand", message)
}

fn operand_path(
    ctx: &mut RecordContext<'_>,
    child: &ResolvedOccurrence<'_>,
    node: &NodeRecord,
    w: f32,
    h: f32,
) -> DesignResult<Option<Path>> {
    if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
        return text_outline(ctx, (&child.occ_id, &child.source_id), node, (w, h));
    }
    ctx.build_node_path_for_ctx(node, w, h)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_boolean_operation(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    children: &[(OccurrenceId, NodeId)],
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> DesignResult<()> {
    let bool_id = match build_boolean_expr(ctx, node, children, world_ts, abs_origin, 0)? {
        BuiltExpr::Expr(expr) => ctx
            .builder
            .push_boolean_at(expr, [world_ts.m02, world_ts.m12])?,
        BuiltExpr::Empty => return ctx.collect_node_paint_diagnostics(node, true, true),
        BuiltExpr::NoChildren => return record_vector_fallback(ctx, node, world_ts, w, h),
    };
    let node_size = [w, h];
    let source = EffectSource::Boolean(bool_id);

    record_drop_shadows(ctx, node, source, node_size)?;
    let fills = fill_layers(&node.fills, node.blend_mode);
    resolve_layers(ctx, fills, node.id.as_str(), |ctx, res| {
        ctx.builder.push_cmd(PaintCmd::FillBoolean {
            bool_id,
            transform: world_ts,
            node_size,
            paint: res.paint,
            blend_mode: res.blend_mode,
            opacity: res.opacity,
        })?;
        Ok(())
    })?;
    record_inner_shadows(ctx, node, source, node_size)?;
    if node.strokes.is_empty() {
        return Ok(());
    }
    let outline = match stroke_line(ctx, bool_id, world_ts) {
        Ok(None) => return ctx.collect_node_paint_diagnostics(node, false, true),
        Ok(Some(path)) => Some(ctx.push_skia_path(&path)?),
        Err(problem) => {
            report_approximate(ctx, node, problem)?;
            None
        }
    };
    for stroke in &node.strokes {
        if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
            ctx.emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false)?;
            continue;
        }
        if let Some(path) = outline {
            let rule = PathFillRule::NonZero;
            emit_single_stroke(ctx, node, stroke, path, rule, world_ts, w, h, false)?;
            continue;
        }
        if let Some(res) = ctx.resolve_paint(&stroke.paint, node.id.as_str())? {
            if node
                .stroke_look
                .as_deref()
                .is_some_and(crate::ir::StrokeLook::has_variable_width)
            {
                ctx.emit_diag(
                    "StrokeLookNotDrawn",
                    node.id.as_str(),
                    "the changing width of this stroke is ignored on a Boolean without an outline; it is an even line"
                        .to_owned(),
                )?;
            }
            if crate::raster::paint::node_has_active_wavering(node) {
                ctx.emit_diag(
                    "StrokeLookNotDrawn",
                    node.id.as_str(),
                    "the wavering of this stroke is ignored on a Boolean without an outline; it is an even line"
                        .to_owned(),
                )?;
            }
            ctx.builder.push_cmd(PaintCmd::StrokeBoolean {
                bool_id,
                transform: world_ts,
                node_size,
                weight: stroke.weight,
                align: stroke.align,
                paint: res.paint,
                blend_mode: res.blend_mode,
                opacity: res.opacity,
            })?;
        }
    }
    Ok(())
}

fn report_approximate(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    problem: &str,
) -> DesignResult<()> {
    let msg = format!("the stroke in or around this Boolean is approximated: {problem}");
    ctx.emit_diag("BooleanStrokeApproximation", node.id.as_str(), msg)
}

/// Solves the Boolean outline at scene scale so tiny local edges under large transforms are not welded away, then maps back to local space.
fn glass_outline(
    ctx: &RecordContext<'_>,
    id: BooleanId,
    world_ts: Transform2D,
) -> Result<Option<Path>, &'static str> {
    let to_scene = transform2d_to_affine(world_ts);
    if to_scene.determinant() == 0.0 {
        return Ok(None);
    }
    let expr = ctx.builder.boolean(id).ok_or("it was not recorded")?;
    let shape = shape_of(ctx, expr, Affine::IDENTITY).ok_or("the outline of a part is broken")?;
    let outline = outline_of(&shape)?;
    Ok(outline.and_then(|outline| skia_path(&outline, to_scene.inverse())))
}

/// The outline of a Boolean in the space of its layer, which its strokes follow.
fn stroke_line(
    ctx: &RecordContext<'_>,
    id: BooleanId,
    world_ts: Transform2D,
) -> Result<Option<Path>, &'static str> {
    let to_scene = transform2d_to_affine(world_ts);
    // A layer squeezed to a line has no area to stroke.
    if to_scene.determinant() == 0.0 {
        return Ok(None);
    }
    let expr = ctx.builder.boolean(id).ok_or("it was not recorded")?;
    let shape = shape_of(ctx, expr, to_scene.inverse()).ok_or("the outline of a part is broken")?;
    let outline = outline_of(&shape)?;
    Ok(outline.and_then(|outline| skia_path(&outline, Affine::IDENTITY)))
}

fn shape_of(ctx: &RecordContext<'_>, expr: &BooleanExpr, to_space: Affine) -> Option<BooleanShape> {
    match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => {
            let path = ctx.builder.path(*path)?.to_tiny_skia_path()?;
            let to_space = to_space * transform2d_to_affine(*transform);
            let is_even_odd = *fill_rule == PathFillRule::EvenOdd;
            Some(BooleanShape::leaf(&path, to_space, is_even_odd))
        }
        BooleanExpr::Combine { op, children } => {
            let parts = children.iter().map(|child| shape_of(ctx, child, to_space));
            Some(BooleanShape::Combine {
                op: *op,
                parts: parts.collect::<Option<_>>()?,
            })
        }
    }
}

fn record_vector_fallback(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    world_ts: Transform2D,
    w: f32,
    h: f32,
) -> DesignResult<()> {
    let path = match node.vector.as_ref() {
        Some(vector) => ctx
            .build_vector_path_for_node(&vector.path_commands, node.id.as_str())?
            .and_then(|p| scale_vector_path_for_node(node, p, w, h)),
        None => None,
    };
    let Some(path) = path else {
        return ctx.collect_node_paint_diagnostics(node, true, true);
    };
    let fill_rule = PathFillRule::from_skia(resolve_fill_rule(node));
    let path = ctx.push_skia_path(&path)?;
    let source = EffectSource::Path {
        path,
        fill_rule,
        transform: world_ts,
    };
    record_drop_shadows(ctx, node, source, [w, h])?;
    record_path_fills(ctx, node, &[(path, fill_rule)], world_ts, [w, h])?;
    record_inner_shadows(ctx, node, source, [w, h])?;
    for stroke in &node.strokes {
        emit_single_stroke(ctx, node, stroke, path, fill_rule, world_ts, w, h, false)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::super::record_scene::record_children_with_masks;
    use super::*;
    use crate::ir::{
        AkDesignDocument, BlendMode, ColorRgba, FontFaceData, Paint, PaintKind, ResolvedView,
        ShapedText, TextData, TextMetrics,
    };
    use crate::limits::{DesignLimits, RequestMemoryBudget};
    use crate::raster::display_list::{DisplayList, RecordInputs};
    use crate::traits::{IconResolver, TextShaper};

    struct NoopServices;

    impl IconResolver for NoopServices {
        fn resolve_svg(&self, _: &str) -> Option<&'static str> {
            None
        }
        fn list_icons(&self) -> Vec<&'static str> {
            Vec::new()
        }
    }

    impl TextShaper for NoopServices {
        fn measure_text(
            &self,
            _: &TextData,
            _: Option<f32>,
            _: Option<f32>,
        ) -> DesignResult<TextMetrics> {
            Ok(TextMetrics::default())
        }
        fn shape_text(
            &self,
            _: &TextData,
            _: Option<f32>,
            _: Option<f32>,
        ) -> DesignResult<ShapedText> {
            Ok(ShapedText::default())
        }
        fn font_face(&self, _: &str) -> Option<FontFaceData> {
            None
        }
        fn available_fonts(&self) -> Vec<String> {
            Vec::new()
        }
    }

    pub(crate) fn solid(r: f32) -> Paint {
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(r, 0.0, 0.0, 1.0),
                token_ref: None,
            },
        }
    }

    pub(crate) fn node(id: &str, kind: NodeKind, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
        let mut transform = Transform2D::identity();
        (transform.m02, transform.m12) = (xywh[0], xywh[1]);
        NodeRecord {
            id: NodeId::new(id),
            kind,
            transform,
            width: xywh[2],
            height: xywh[3],
            children: children.iter().map(|c| NodeId::new(*c)).collect(),
            ..NodeRecord::default()
        }
    }

    /// The commands that `record` adds for a document of `nodes`.
    pub(crate) fn record_with(
        nodes: Vec<NodeRecord>,
        resolved: &ResolvedView,
        record: impl FnOnce(&mut RecordContext<'_>) -> DesignResult<()>,
    ) -> DisplayList {
        let doc = AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        };
        record_doc(&doc, resolved, record)
    }

    /// The commands that `record` adds for `doc`.
    pub(crate) fn record_doc(
        doc: &AkDesignDocument,
        resolved: &ResolvedView,
        record: impl FnOnce(&mut RecordContext<'_>) -> DesignResult<()>,
    ) -> DisplayList {
        let svc = NoopServices;
        let inputs = RecordInputs {
            doc,
            resolved,
            shaper: &svc,
            icons: &svc,
            prepared: None,
            cosmic_shaper: None,
            limits: DesignLimits::default(),
            budget: RequestMemoryBudget::new(4 * 1024 * 1024),
            emoji: crate::ir::EmojiSource::Auto,
            font_dirs: &[],
        };
        let mut ctx = RecordContext::new(inputs, [0.0, 0.0, 200.0, 200.0], None).unwrap();
        record(&mut ctx).unwrap();
        ctx.finish()
    }

    pub(crate) fn record_root(
        nodes: Vec<NodeRecord>,
        resolved: &ResolvedView,
        root: &str,
    ) -> DisplayList {
        let roots = [(OccurrenceId::new(root), NodeId::new(root))];
        record_with(nodes, resolved, |ctx| {
            record_children_with_masks(ctx, &roots, Transform2D::identity(), None)
        })
    }

    pub(crate) fn command_tags(list: &DisplayList) -> Vec<&'static str> {
        list.commands
            .iter()
            .map(|cmd| match cmd {
                PaintCmd::BeginSubtree { .. } => "begin",
                PaintCmd::EndSubtree => "end",
                PaintCmd::FillPath { .. } => "fill",
                PaintCmd::StrokePath { .. } => "stroke",
                PaintCmd::PushClip { .. } => "clip",
                PaintCmd::PopClip => "unclip",
                PaintCmd::PushIsolatedLayer { .. } => "iso",
                PaintCmd::PopIsolatedLayer => "uniso",
                PaintCmd::PushPassThroughLayer { .. } => "pass",
                PaintCmd::PopPassThroughLayer => "unpass",
                PaintCmd::PushMaskGroup { .. } => "mask",
                PaintCmd::BeginMaskContent => "masked",
                PaintCmd::PopMaskGroup => "unmask",
                PaintCmd::BackgroundBlur { .. } => "bgblur",
                PaintCmd::Glass { .. } => "glass",
                PaintCmd::ApplyNoise { .. } => "noise",
                PaintCmd::DropShadow { .. } => "drop",
                PaintCmd::InnerShadow { .. } => "inner",
                PaintCmd::FillBoolean { .. } => "fillbool",
                PaintCmd::StrokeBoolean { .. } => "strokebool",
                PaintCmd::DrawSvgIcon { .. } => "svg",
                PaintCmd::DrawInlineImage { .. } => "inline",
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{command_tags, node, record_root, solid};
    use super::*;
    use crate::ir::{
        BlendMode, ColorRgba, Effect, EffectKind, ResolvedView, Stroke, StrokeAlign, VectorData,
    };

    const BOX: [f32; 4] = [100.0, 50.0, 40.0, 30.0];

    fn styled_boolean(id: &str, op: BooleanOp, children: &[&str]) -> NodeRecord {
        let mut n = node(id, NodeKind::BooleanOperation, BOX, children);
        n.boolean_op = Some(op);
        n.fills = vec![solid(0.5)];
        n.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 2.0,
            align: StrokeAlign::Outside,
            ..Stroke::default()
        }];
        n.effects = [
            EffectKind::InnerShadow {
                color: ColorRgba::default(),
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 2.0,
                spread: 0.0,
            },
            EffectKind::DropShadow {
                color: ColorRgba::default(),
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 2.0,
                spread: 0.0,
                show_shadow_behind_node: true,
            },
        ]
        .into_iter()
        .map(|kind| Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        })
        .collect();
        n
    }

    fn rect(id: &str, x: f32, y: f32) -> NodeRecord {
        node(id, NodeKind::Rectangle, [x, y, 10.0, 10.0], &[])
    }

    fn leaf_origin(expr: &BooleanExpr) -> (f32, f32) {
        let BooleanExpr::Leaf { transform, .. } = expr else {
            panic!("expected leaf");
        };
        (transform.m02, transform.m12)
    }

    #[test]
    fn nested_operands_keep_order_and_scene_space_transforms() {
        let mut nested = node(
            "n",
            NodeKind::BooleanOperation,
            [5.0, 6.0, 20.0, 20.0],
            &["c", "d"],
        );
        nested.boolean_op = Some(BooleanOp::Exclude);
        let mut hidden = rect("h", 9.0, 9.0);
        hidden.visible = false;
        let list = record_root(
            vec![
                styled_boolean("root", BooleanOp::Subtract, &["a", "h", "n", "b"]),
                rect("a", 1.0, 2.0),
                hidden,
                nested,
                rect("b", 3.0, 4.0),
                rect("c", 1.0, 1.0),
                rect("d", 2.0, 2.0),
            ],
            &ResolvedView::default(),
            "root",
        );
        assert_eq!(
            command_tags(&list),
            ["begin", "drop", "fillbool", "inner", "stroke", "end"]
        );
        let [
            BooleanExpr::Combine {
                op: BooleanOp::Subtract,
                children,
            },
        ] = list.booleans.as_slice()
        else {
            panic!("expected one subtract expression");
        };
        assert_eq!(children.len(), 3);
        assert_eq!(leaf_origin(&children[0]), (101.0, 52.0));
        assert_eq!(leaf_origin(&children[2]), (103.0, 54.0));
        let BooleanExpr::Combine {
            op: BooleanOp::Exclude,
            children: inner,
        } = &children[1]
        else {
            panic!("expected nested exclude");
        };
        assert_eq!(leaf_origin(&inner[0]), (106.0, 57.0));
        assert_eq!(leaf_origin(&inner[1]), (107.0, 58.0));
    }

    #[test]
    fn childless_boolean_falls_back_to_its_vector_path() {
        let mut root = styled_boolean("root", BooleanOp::Union, &[]);
        root.vector = Some(VectorData {
            path_commands: vec!["M0 0L10 0L10 10Z".to_owned()],
            ..VectorData::default()
        });
        let list = record_root(vec![root], &ResolvedView::default(), "root");
        assert_eq!(
            command_tags(&list),
            ["begin", "drop", "fill", "inner", "stroke", "end"]
        );
        assert!(list.booleans.is_empty());
        assert!(matches!(
            list.commands[1],
            PaintCmd::DropShadow {
                source: EffectSource::Path { .. },
                show_behind_node: true,
                ..
            }
        ));
    }
}
