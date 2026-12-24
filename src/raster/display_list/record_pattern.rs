//! Pattern paints: the subtree of the tile's source node, recorded once per tile under a clip to the filled path.
use std::collections::BTreeSet;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, NodeId, NodeKind, NodeRecord, Paint, PaintKind, PatternAlignment,
    PatternPaint, PatternTileType, PatternWords, ResolvedView, Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, compose_transform2d, resolve_occurrence, resolve_root_occurrence,
};
#[cfg(feature = "gpu")]
use crate::raster::gpu::MAX_GPU_DRAW_CALLS;
use crate::raster::resolve_occurrence_box;

use super::record_ctx::{RecordContext, SceneRemap};
use super::record_scene::record_node_subtree;
use super::{PaintCmd, PathFillRule, PathId};

/// The same cap without the GPU renderer, so that a display list does not depend on the build.
#[cfg(not(feature = "gpu"))]
const MAX_GPU_DRAW_CALLS: u64 = 100_000;

/// `Ok(true)`: pattern fill recorded, caller skips the plain fill; `Ok(false)`: not handled, caller records it as before.
///
/// A pattern that cannot be drawn counts as recorded once its own diagnostic is emitted. One that names no source
/// is not handled, so the caller reports it like any other unsupported paint.
pub(super) fn try_record_pattern_fill(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    fill: &Paint,
    targets: &[(PathId, PathFillRule)],
    transform: Transform2D,
    node_size: [f32; 2],
) -> DesignResult<bool> {
    let PaintKind::Pattern { raw } = &fill.kind else {
        return Ok(false);
    };
    if !fill.visible || fill.opacity.is_nan() || fill.opacity <= 0.0 {
        return Ok(true);
    }
    let node_id = node.id.as_str();
    let words = PatternWords::from_raw(raw);
    let named = words
        .as_ref()
        .map(|words| NodeId::new(words.source.as_str()));
    let decoded = match &words {
        Some(words) => Ok(Some(words.paint())),
        None => ctx.decode_pattern(raw),
    };
    let pattern = match decoded {
        Ok(Some(pattern)) => pattern,
        Ok(None) => return Ok(false),
        Err(DesignError::Codec(reason)) => {
            let message = format!("pattern paint skipped: {reason}");
            ctx.emit_diag("PatternPaintInvalid", node_id, message)?;
            return Ok(true);
        }
        Err(err) => return Err(err),
    };
    let (source_name, source_id) = match (named, pattern.source) {
        (Some(id), _) => (id.to_string(), Some(id)),
        (None, Some(guid)) => (guid.to_string(), ctx.node_of_wire_guid(guid)),
        (None, None) => return Ok(false),
    };

    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let source = source_id.and_then(|id| resolve_root_occurrence(doc, resolved, &id));
    let Some(source) = source else {
        let message =
            format!("pattern paint skipped: its source node {source_name} is not in the document");
        ctx.emit_diag("PatternSourceMissing", node_id, message)?;
        return Ok(true);
    };
    let source_id = source.source_id.clone();
    if ctx.pattern_sources.contains(&source_id) || is_within(doc, &node.id, &source_id) {
        let message = format!("pattern paint skipped: its source node {source_id} contains it");
        ctx.emit_diag("PatternSourceCycle", node_id, message)?;
        return Ok(true);
    }
    if ctx.pattern_sources.len() >= ctx.limits.max_instance_depth {
        let message = format!(
            "pattern paint skipped: patterns nest deeper than the limit of {} levels",
            ctx.limits.max_instance_depth
        );
        ctx.emit_diag("PatternNestingLimit", node_id, message)?;
        return Ok(true);
    }

    let (_, _, w, h) = resolve_occurrence_box(resolved, &source.occ_id, &source.node, None);
    let is_hidden = !source.node.visible || source.node.opacity <= 0.0;
    let grid = TileGrid::new(&pattern, node_size, [w, h]).filter(|_| !is_hidden);
    let Some(grid) = grid else {
        let reason = if is_hidden {
            "is hidden"
        } else {
            "has no usable tile size"
        };
        let message = format!("pattern paint skipped: its source node {source_id} {reason}");
        ctx.emit_diag("PatternSourceNotDrawable", node_id, message)?;
        return Ok(true);
    };
    let stored_world = resolved.world_transforms.get(&source.occ_id).copied();
    if let Some(world) = stored_world
        && SceneRemap::between(world, transform).is_none()
    {
        let message =
            format!("pattern paint skipped: its source node {source_id} is scaled to nothing");
        ctx.emit_diag("PatternSourceNotDrawable", node_id, message)?;
        return Ok(true);
    }
    if pattern.has_transform {
        let message = "the rotation or transform of a pattern paint is not applied".to_owned();
        ctx.emit_diag("PatternTransformIgnored", node_id, message)?;
    }
    if has_unexpanded_instance(doc, resolved, &source, &mut BTreeSet::new()) {
        let message = format!(
            "pattern source node {source_id} holds an instance that was not expanded, so its layers are missing"
        );
        ctx.emit_diag("PatternSourceInstanceNotExpanded", node_id, message)?;
    }

    let painter = TilePainter {
        source: &source,
        stored_world,
        grid,
        world: transform,
    };
    ctx.pattern_sources.push(source_id);
    let recorded = targets
        .iter()
        .try_for_each(|&target| painter.record(ctx, node_id, fill, target));
    ctx.pattern_sources.pop();
    recorded.map(|()| true)
}

/// Is `node` the node `root`, or one below it?
fn is_within(doc: &AkDesignDocument, node: &NodeId, root: &NodeId) -> bool {
    let mut at = Some(node);
    // A walk longer than the document is a cycle.
    for _ in 0..=doc.nodes.len() {
        let Some(id) = at else {
            return false;
        };
        if id == root {
            return true;
        }
        at = doc.nodes.get(id).and_then(|record| record.parent.as_ref());
    }
    false
}

/// Instances are expanded only below the page roots that a view resolves, and a source may lie outside them.
fn has_unexpanded_instance(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    seen: &mut BTreeSet<NodeId>,
) -> bool {
    if occ.node.kind == NodeKind::Instance && !resolved.instances.contains_key(&occ.occ_id) {
        return true;
    }
    // Below an expanded instance everything is expanded.
    if resolved.instances.contains_key(&occ.occ_id) || !seen.insert(occ.source_id.clone()) {
        return false;
    }
    occ.children.iter().any(|(child_occ, child_src)| {
        resolve_occurrence(doc, resolved, child_occ, child_src)
            .is_some_and(|child| has_unexpanded_instance(doc, resolved, &child, seen))
    })
}

/// Where the tiles lie along one axis: tile `i` covers `[start + i * pitch, start + i * pitch + size]`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Axis {
    start: f64,
    pitch: f64,
    size: f64,
}

impl Axis {
    fn new(alignment: PatternAlignment, extent: f32, tile: f32, spacing: f32) -> Option<Self> {
        let (extent, size) = (f64::from(extent), f64::from(tile));
        let pitch = size * (1.0 + f64::from(spacing));
        let start = match alignment {
            PatternAlignment::Start => 0.0,
            PatternAlignment::Center => (extent - size) / 2.0,
            PatternAlignment::End => extent - size,
        };
        let is_usable = start.is_finite() && pitch.is_finite() && size > 0.0 && pitch > 0.0;
        is_usable.then_some(Self { start, pitch, size })
    }

    /// Moves odd lines of the other axis by half a tile.
    fn staggered(self, line: i64) -> Self {
        let shift = if line.rem_euclid(2) == 1 {
            self.pitch / 2.0
        } else {
            0.0
        };
        Self {
            start: self.start + shift,
            ..self
        }
    }

    fn at(self, index: i64) -> f64 {
        self.start + index as f64 * self.pitch
    }

    /// The tiles that overlap `low..high`.
    fn tiles(self, low: f32, high: f32) -> std::ops::Range<i64> {
        let first = ((f64::from(low) - self.start - self.size) / self.pitch).floor() as i64;
        let last = ((f64::from(high) - self.start) / self.pitch).ceil() as i64;
        first.saturating_add(1)..last
    }
}

fn count(range: &std::ops::Range<i64>) -> u64 {
    u64::try_from(range.end.saturating_sub(range.start)).unwrap_or(0)
}

/// The tiles of one pattern in the space of the filled node.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TileGrid {
    x: Axis,
    y: Axis,
    tile_type: PatternTileType,
    scale: f32,
}

impl TileGrid {
    /// `None` when the tiles would have no size or not advance.
    fn new(pattern: &PatternPaint, node_size: [f32; 2], source_size: [f32; 2]) -> Option<Self> {
        let scale = pattern.scaling_factor;
        let axis = |alignment, at: usize| {
            let tile = source_size[at] * scale;
            Axis::new(alignment, node_size[at], tile, pattern.spacing[at])
        };
        Some(Self {
            x: axis(pattern.horizontal_alignment, 0)?,
            y: axis(pattern.vertical_alignment, 1)?,
            tile_type: pattern.tile_type,
            scale,
        })
    }

    /// At least as many tiles as [`Self::origins`] yields; exact unless they are staggered.
    fn max_tiles(self, [x0, y0, x1, y1]: [f32; 4]) -> u64 {
        let widest = |axis: Axis, low, high| {
            count(&axis.tiles(low, high)).max(count(&axis.staggered(1).tiles(low, high)))
        };
        match self.tile_type {
            PatternTileType::Rectangular => {
                count(&self.x.tiles(x0, x1)).saturating_mul(count(&self.y.tiles(y0, y1)))
            }
            PatternTileType::HorizontalHexagonal => {
                widest(self.x, x0, x1).saturating_mul(count(&self.y.tiles(y0, y1)))
            }
            PatternTileType::VerticalHexagonal => {
                widest(self.y, y0, y1).saturating_mul(count(&self.x.tiles(x0, x1)))
            }
        }
    }

    /// The top left corner of every tile that overlaps the box, line by line.
    fn origins(self, [x0, y0, x1, y1]: [f32; 4]) -> impl Iterator<Item = [f32; 2]> {
        let by_column = self.tile_type == PatternTileType::VerticalHexagonal;
        let (outer, inner, outer_box, inner_box) = if by_column {
            (self.x, self.y, (x0, x1), (y0, y1))
        } else {
            (self.y, self.x, (y0, y1), (x0, x1))
        };
        let is_staggered = self.tile_type != PatternTileType::Rectangular;
        outer.tiles(outer_box.0, outer_box.1).flat_map(move |line| {
            let along = if is_staggered {
                inner.staggered(line)
            } else {
                inner
            };
            let across = outer.at(line) as f32;
            along.tiles(inner_box.0, inner_box.1).map(move |index| {
                let along = along.at(index) as f32;
                if by_column {
                    [across, along]
                } else {
                    [along, across]
                }
            })
        })
    }
}

struct TilePainter<'a> {
    source: &'a ResolvedOccurrence<'a>,
    /// Where the view places the source itself, when it lies on a resolved page.
    stored_world: Option<Transform2D>,
    grid: TileGrid,
    /// From the filled node to the scene.
    world: Transform2D,
}

impl TilePainter<'_> {
    fn record(
        &self,
        ctx: &mut RecordContext<'_>,
        node_id: &str,
        fill: &Paint,
        (path, fill_rule): (PathId, PathFillRule),
    ) -> DesignResult<()> {
        let Some(data) = ctx.builder.path(path).filter(|data| !data.is_empty()) else {
            return Ok(());
        };
        let bounds = data.bounds;
        let tiles = self.grid.max_tiles(bounds);
        if tiles == 0 {
            return Ok(());
        }
        let before = ctx.builder.commands.len();
        // Every tile takes at least the two commands of its subtree.
        if !fits_draw_limit(before, tiles, 2) {
            return emit_draw_limit(ctx, node_id, tiles);
        }

        let blend_mode = match fill.blend_mode {
            BlendMode::PassThrough => BlendMode::Normal,
            other => other,
        };
        let needs_layer = fill.opacity < 1.0 || blend_mode != BlendMode::Normal;
        if needs_layer {
            ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: fill.opacity.clamp(0.0, 1.0),
                blend_mode,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })?;
        }
        ctx.builder.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule,
            transform: self.world,
            inverted: false,
        })?;
        let first_tile = ctx.builder.commands.len();
        for (index, origin) in self.grid.origins(bounds).enumerate() {
            self.record_tile(ctx, origin)?;
            // What one tile costs is known only now; all of them cost the same.
            let cost = ctx.builder.commands.len() - first_tile;
            if index == 0 && !fits_draw_limit(first_tile, tiles, cost) {
                // The tile is balanced, so without it the clip is still the innermost open scope.
                ctx.builder.truncate_commands(first_tile);
                emit_draw_limit(ctx, node_id, tiles)?;
                break;
            }
        }
        ctx.builder.push_cmd(PaintCmd::PopClip)?;
        if needs_layer {
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
        }
        Ok(())
    }

    fn record_tile(&self, ctx: &mut RecordContext<'_>, [x, y]: [f32; 2]) -> DesignResult<()> {
        let scale = self.grid.scale;
        let place = Transform2D {
            m00: scale,
            m11: scale,
            m02: x,
            m12: y,
            ..Transform2D::identity()
        };
        let tile_world = compose_transform2d(self.world, place);
        let remap = self
            .stored_world
            .and_then(|stored| SceneRemap::between(stored, tile_world));
        let first = ctx.builder.commands.len();
        // `remap` leads from the page straight to this tile; without one the page's own still holds.
        let tile_remap = remap.or(ctx.page_remap);
        let outer = std::mem::replace(&mut ctx.scene_remap, tile_remap);
        let recorded = record_node_subtree(
            ctx,
            &self.source.occ_id,
            &self.source.source_id,
            Transform2D::identity(),
            None,
            Some(tile_world),
        );
        ctx.scene_remap = outer;
        recorded?;
        if remap.is_some() {
            drop_stored_bounds(&mut ctx.builder.commands[first..]);
        }
        Ok(())
    }
}

/// Bounds taken from the view hold where the source lies, not where its tile is drawn.
fn drop_stored_bounds(commands: &mut [PaintCmd]) {
    for cmd in commands {
        match cmd {
            PaintCmd::BeginSubtree { cull_bounds, .. } => *cull_bounds = None,
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds, ..
            } => *roi_scene_bounds = None,
            _ => {}
        }
    }
}

fn fits_draw_limit(recorded: usize, tiles: u64, commands_per_tile: usize) -> bool {
    tiles
        .saturating_mul(commands_per_tile as u64)
        .saturating_add(recorded as u64)
        <= MAX_GPU_DRAW_CALLS
}

fn emit_draw_limit(ctx: &mut RecordContext<'_>, node_id: &str, tiles: u64) -> DesignResult<()> {
    let message = format!(
        "pattern paint skipped: {tiles} tiles exceed what is left of the limit of {MAX_GPU_DRAW_CALLS} draw commands"
    );
    ctx.emit_diag("PatternDrawLimit", node_id, message)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::super::origin_tests::record_export;
    use super::super::record_boolean::test_support::{
        command_tags, node, record_doc, record_root, solid,
    };
    use super::super::record_scene::record_children_with_masks;
    use super::*;
    use crate::ir::{
        AkDesignDocument, CornerRadii, DerivedTextData, DerivedTextGlyph, OccurrenceId,
        PreservedFigData, PropertyValue, RawBlobRef, TextData, UnknownPaintRaw, WireGuid,
    };
    use crate::kiwi::schema_table::try_default_fig_schema;
    use crate::raster::display_list::DisplayList;

    const BOX: [f32; 4] = [100.0, 50.0, 40.0, 20.0];

    fn property<const N: usize>(entries: [(&str, PropertyValue); N]) -> PropertyValue {
        PropertyValue::Object(entries.map(|(key, value)| (key.to_owned(), value)).into())
    }

    /// Tiles of node `1:source`, with a gap of one tile.
    fn pattern<const N: usize>(source: u64, fields: [(&str, PropertyValue); N]) -> Paint {
        let id = property([
            ("sessionID", PropertyValue::Uint(1)),
            ("localID", PropertyValue::Uint(source)),
        ]);
        let gap = || PropertyValue::Float(1.0);
        let PropertyValue::Object(mut map) = property([
            ("sourceNodeId", id),
            ("patternSpacing", property([("x", gap()), ("y", gap())])),
        ]) else {
            unreachable!("`property` builds objects");
        };
        map.extend(fields.map(|(key, value)| (key.to_owned(), value)));
        Paint {
            kind: PaintKind::Pattern {
                raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(map)),
            },
            ..solid(0.0)
        }
    }

    fn filled(paint: Paint) -> NodeRecord {
        let mut root = node("root", NodeKind::Rectangle, BOX, &[]);
        root.fills = vec![paint];
        root
    }

    /// `1:2`, a 10x5 frame far away from what it fills, with one dot at (1, 2).
    fn tile() -> [NodeRecord; 2] {
        let frame = node("1:2", NodeKind::Frame, [500.0, 600.0, 10.0, 5.0], &["dot"]);
        let mut dot = node("dot", NodeKind::Rectangle, [1.0, 2.0, 2.0, 2.0], &[]);
        dot.parent = Some(NodeId::new("1:2"));
        dot.fills = vec![solid(0.5)];
        [frame, dot]
    }

    fn record(root: NodeRecord, resolved: &ResolvedView) -> DisplayList {
        let mut nodes = vec![root];
        nodes.extend(tile());
        record_root(nodes, resolved, "root")
    }

    /// Scale and scene position of every drawn dot.
    fn dots(list: &DisplayList) -> Vec<(f32, f32, f32)> {
        let fills = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath { transform, .. } => {
                Some((transform.m00, transform.m02, transform.m12))
            }
            _ => None,
        });
        fills.collect()
    }

    fn codes(list: &DisplayList) -> Vec<&str> {
        list.diagnostics.iter().map(|d| d.code.as_str()).collect()
    }

    #[test]
    fn pattern_fields_cover_every_layout_and_reject_unknown_ones() {
        let decode = |paint: Paint| {
            let PaintKind::Pattern { raw } = &paint.kind else {
                panic!("expected a pattern, got {:?}", paint.kind);
            };
            PatternPaint::from_raw(try_default_fig_schema().unwrap(), raw)
        };
        let text = |value: &str| PropertyValue::String(value.to_owned());
        let paint = pattern(
            2,
            [
                ("scale", PropertyValue::Float(2.0)),
                ("patternTileType", text("VERTICAL_HEXAGONAL")),
                ("horizontalAlignment", text("CENTER")),
                ("verticalAlignment", text("END")),
                ("rotation", PropertyValue::Float(30.0)),
            ],
        );
        let expected = PatternPaint {
            source: Some(WireGuid::new(1, 2)),
            tile_type: PatternTileType::VerticalHexagonal,
            scaling_factor: 2.0,
            spacing: [1.0, 1.0],
            horizontal_alignment: PatternAlignment::Center,
            vertical_alignment: PatternAlignment::End,
            has_transform: true,
        };
        assert_eq!(decode(paint).unwrap(), Some(expected));

        // The older `spacing` counts only without `patternSpacing`.
        let gap = ("spacing", PropertyValue::Float(0.25));
        let old = pattern(2, [gap, ("patternSpacing", PropertyValue::Null)]);
        assert_eq!(decode(old).unwrap().unwrap().spacing, [0.25; 2]);

        let odd = pattern(2, [("patternTileType", text("SPIRAL"))]);
        assert!(decode(odd.clone()).is_err());
        let list = record(filled(odd), &ResolvedView::default());
        assert_eq!(codes(&list), ["PatternPaintInvalid"]);
    }

    #[test]
    fn tiles_repeat_the_source_under_a_clip() {
        let list = record(filled(pattern(2, [])), &ResolvedView::default());
        assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
        let expected = [
            (1.0, 101.0, 52.0),
            (1.0, 121.0, 52.0),
            (1.0, 101.0, 62.0),
            (1.0, 121.0, 62.0),
        ];
        assert_eq!(dots(&list), expected);
        let tags = command_tags(&list);
        assert_eq!(tags[..5], ["begin", "clip", "begin", "begin", "fill"]);
        assert_eq!(tags[tags.len() - 2..], ["unclip", "end"]);
        assert!(!tags.contains(&"iso"));
        for cmd in &list.commands {
            if let PaintCmd::BeginSubtree { end_index, .. } = cmd {
                let end = &list.commands[*end_index as usize];
                assert_eq!(end, &PaintCmd::EndSubtree);
            }
        }
    }

    #[test]
    fn opacity_and_blend_mode_apply_to_all_tiles_at_once() {
        for (opacity, blend_mode, layered) in [
            (0.5, BlendMode::Normal, true),
            (1.0, BlendMode::Multiply, true),
            (1.0, BlendMode::PassThrough, false),
        ] {
            let paint = Paint {
                opacity,
                blend_mode,
                ..pattern(2, [])
            };
            let list = record(filled(paint), &ResolvedView::default());
            let layers = list.commands.iter().filter(|cmd| {
                matches!(cmd, PaintCmd::PushIsolatedLayer { opacity: o, blend_mode: b, .. }
                    if (*o, *b) == (opacity, blend_mode))
            });
            assert_eq!(layers.count(), usize::from(layered), "{blend_mode:?}");
            assert_eq!(dots(&list).len(), 4);
        }
        let hidden = Paint {
            visible: false,
            ..pattern(2, [])
        };
        let list = record(filled(hidden), &ResolvedView::default());
        assert_eq!(command_tags(&list), ["begin", "end"]);
        assert!(list.diagnostics.is_empty());
    }

    #[test]
    fn a_source_on_a_resolved_page_is_moved_with_its_stored_layers() {
        let stored = |x: f32, y: f32| Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        };
        let resolved = ResolvedView {
            world_transforms: [
                (OccurrenceId::new("1:2"), stored(500.0, 600.0)),
                (OccurrenceId::new("dot"), stored(501.0, 602.0)),
            ]
            .into(),
            ..ResolvedView::default()
        };
        let scale = ("scale", PropertyValue::Float(2.0));
        let list = record(filled(pattern(2, [scale])), &resolved);
        assert_eq!(dots(&list), [(2.0, 102.0, 54.0)]);
        assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
    }

    #[test]
    fn tiles_of_a_node_far_out_on_the_page_match_those_at_the_origin() {
        let moved = |x: f32, y: f32| Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        };
        let on_page = ResolvedView {
            world_transforms: [
                (OccurrenceId::new("1:2"), moved(500.0, 600.0)),
                (OccurrenceId::new("dot"), moved(501.0, 602.0)),
            ]
            .into(),
            ..ResolvedView::default()
        };
        for resolved in [ResolvedView::default(), on_page] {
            let record_at = |x: f32, y: f32| {
                let mut root = filled(pattern(2, []));
                (root.transform.m02, root.transform.m12) = (x, y);
                let mut nodes = vec![root];
                nodes.extend(tile());
                record_export(nodes, &resolved)
            };
            let far = record_at(18220.25, -9000.5);
            assert_eq!(far.commands, record_at(0.25, -0.5).commands);
            let expected = [
                (1.0, 1.25, 1.5),
                (1.0, 21.25, 1.5),
                (1.0, 1.25, 11.5),
                (1.0, 21.25, 11.5),
            ];
            assert_eq!(dots(&far), expected);
        }
    }

    #[test]
    fn a_pattern_in_its_own_source_is_reported() {
        let mut root = filled(pattern(2, []));
        root.children = vec![NodeId::new("1:2")];
        let [frame, mut dot] = tile();
        dot.fills = vec![pattern(2, [])];
        let list = record_root(vec![root, frame, dot], &ResolvedView::default(), "root");
        assert_eq!(codes(&list), ["PatternSourceCycle"]);
        assert_eq!(list.diagnostics[0].node_id.as_deref(), Some("dot"));

        // `1:2` tiles `1:3`, which tiles `1:2` again.
        let [frame, mut dot] = tile();
        dot.fills = vec![pattern(3, [])];
        let mut other = node("1:3", NodeKind::Rectangle, [0.0, 0.0, 2.0, 2.0], &[]);
        other.fills = vec![pattern(2, [])];
        let nodes = vec![filled(pattern(2, [])), frame, dot, other];
        let list = record_root(nodes, &ResolvedView::default(), "root");
        assert_eq!(codes(&list), ["PatternSourceCycle"]);
        assert_eq!(list.diagnostics[0].node_id.as_deref(), Some("1:3"));
    }

    #[test]
    fn what_cannot_be_tiled_is_reported_and_draws_nothing() {
        let tiny = ("scale", PropertyValue::Float(0.001));
        let none = ("scale", PropertyValue::Float(0.0));
        for (paint, code) in [
            (pattern(99, []), "PatternSourceMissing"),
            (pattern(2, [tiny]), "PatternDrawLimit"),
            (pattern(2, [none]), "PatternSourceNotDrawable"),
        ] {
            let list = record(filled(paint), &ResolvedView::default());
            assert_eq!(codes(&list), [code]);
            assert_eq!(command_tags(&list), ["begin", "end"], "{code}");
        }

        let mut paint = pattern(2, []);
        paint.kind = PaintKind::Pattern {
            raw: UnknownPaintRaw::default(),
        };
        let list = record(filled(paint), &ResolvedView::default());
        assert_eq!(codes(&list), ["UnsupportedPaintDiagnostic"]);
    }

    #[test]
    fn a_tile_that_turns_out_too_expensive_is_taken_back() {
        // 200 x 200 tiles pass the first check with two commands each, and fail with the five of `1:2` and its dot.
        let scale = ("scale", PropertyValue::Float(0.01));
        let list = record(filled(pattern(2, [scale])), &ResolvedView::default());
        assert_eq!(codes(&list), ["PatternDrawLimit"]);
        assert_eq!(command_tags(&list), ["begin", "clip", "unclip", "end"]);
    }

    #[test]
    fn rounded_rects_keep_their_paths_in_tiles_and_after_a_tile_is_taken_back() {
        for (scale, codes_and_entries) in
            [(1.0, (vec![], 6)), (0.01, (vec!["PatternDrawLimit"], 3))]
        {
            let mut root = node("root", NodeKind::Frame, BOX, &["a", "b"]);
            root.fills = vec![solid(0.5)];
            root.corner_radii = CornerRadii::uniform(4.0);
            let round = |id, paint, radius| NodeRecord {
                corner_radii: CornerRadii::uniform(radius),
                fills: vec![paint],
                ..node(id, NodeKind::Rectangle, [0.0, 0.0, 40.0, 20.0], &[])
            };
            let scale = ("scale", PropertyValue::Float(scale));
            let [frame, mut dot] = tile();
            dot.corner_radii = CornerRadii::uniform(0.5);
            let nodes = vec![
                root,
                round("a", pattern(2, [scale]), 0.0),
                round("b", solid(0.5), 6.0),
                frame,
                dot,
            ];
            let list = record_root(nodes, &ResolvedView::default(), "root");
            let radii = list.rounded_rects().iter().map(|(_, r)| r.radii[0]);
            let radii: Vec<_> = radii.collect();
            assert_eq!((codes(&list), radii.len()), codes_and_entries);
            assert_eq!((radii[0], radii[radii.len() - 1]), (4.0, 6.0));
            assert!(radii[1..radii.len() - 1].iter().all(|r| *r == 0.5));
            for cmd in &list.commands {
                let PaintCmd::FillPath {
                    path, node_size, ..
                } = cmd
                else {
                    continue;
                };
                let [w, h] = *node_size;
                assert_eq!(list.rounded_rect(*path).unwrap().rect, [0.0, 0.0, w, h]);
            }
        }
    }

    /// Tiles whose frame shows a text of two saved glyphs that overlap, and nothing else.
    fn record_text_tiles(scale: f64, resolved: &ResolvedView) -> DisplayList {
        let guid = WireGuid::new(1, 7);
        let mut blob = Vec::new();
        for (cmd, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 0.5, 0.0), (2, 0.5, 0.7)] {
            blob.push(cmd);
            blob.extend([x, y].iter().flat_map(|v| v.to_le_bytes()));
        }
        blob.push(0);
        let blob = RawBlobRef {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
            ..RawBlobRef::default()
        };
        let glyph = |x| DerivedTextGlyph {
            position_x: Some(x),
            position_y: Some(4.0),
            font_size: 4.0,
            ..DerivedTextGlyph::default()
        };
        let derived = DerivedTextData {
            glyphs: vec![glyph(1.0), glyph(2.0)],
            ..DerivedTextData::default()
        };
        let mut preserved = PreservedFigData::default();
        preserved.extra_blobs.insert(0, blob);
        preserved.derived_text.insert(guid, derived);

        let mut text = node("dot", NodeKind::Text, [1.0, 0.0, 8.0, 5.0], &[]);
        text.parent = Some(NodeId::new("1:2"));
        text.wire_guid = Some(guid);
        text.text = Some(TextData {
            content: "ll".to_owned(),
            ..TextData::default()
        });
        text.text.as_mut().unwrap().default_style.font_size = 4.0;
        text.fills = vec![Paint {
            opacity: 0.5,
            ..solid(1.0)
        }];
        let [frame, _] = tile();
        let root = filled(pattern(2, [("scale", PropertyValue::Float(scale))]));
        let doc = AkDesignDocument {
            nodes: [root, frame, text].map(|n| (n.id.clone(), n)).into(),
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        };
        let roots = [(OccurrenceId::new("root"), NodeId::new("root"))];
        record_doc(&doc, resolved, |ctx| {
            record_children_with_masks(ctx, &roots, Transform2D::identity(), None)
        })
    }

    #[test]
    fn every_tile_keeps_the_glyph_run_of_its_text() {
        let mut stored = ResolvedView::default();
        let world = Transform2D {
            m02: 500.0,
            m12: 600.0,
            ..Transform2D::identity()
        };
        let source = OccurrenceId::new("1:2");
        stored.world_transforms.insert(source, world);
        for resolved in [ResolvedView::default(), stored] {
            let list = record_text_tiles(1.0, &resolved);
            assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
            let fills = |at: &usize| matches!(list.commands[*at], PaintCmd::FillPath { .. });
            let fills: Vec<usize> = (0..list.commands.len()).filter(fills).collect();
            assert_eq!(fills.len(), 4 * 2, "four tiles of two glyphs");
            let runs = list.glyph_runs().iter().map(|run| run.commands());
            let expected = fills.chunks(2).map(|pair| pair[0]..pair[1] + 1);
            assert!(runs.eq(expected), "{:?}", list.glyph_runs());
        }

        let list = record_text_tiles(0.01, &ResolvedView::default());
        assert_eq!(codes(&list), ["PatternDrawLimit"]);
        assert_eq!(command_tags(&list), ["begin", "clip", "unclip", "end"]);
        assert!(list.glyph_runs().is_empty(), "{:?}", list.glyph_runs());
    }

    fn typed(tile_type: PatternTileType, alignment: PatternAlignment) -> PatternPaint {
        PatternPaint {
            source: None,
            tile_type,
            scaling_factor: 1.0,
            spacing: [1.0, 1.0],
            horizontal_alignment: alignment,
            vertical_alignment: alignment,
            has_transform: false,
        }
    }

    fn origins(pattern: &PatternPaint, size: [f32; 2], tile: [f32; 2]) -> Vec<[f32; 2]> {
        let grid = TileGrid::new(pattern, size, tile).unwrap();
        let bounds = [0.0, 0.0, size[0], size[1]];
        let origins: Vec<_> = grid.origins(bounds).collect();
        assert!(origins.len() as u64 <= grid.max_tiles(bounds));
        origins
    }

    #[test]
    fn alignment_anchors_one_tile_and_repeats_it_both_ways() {
        let rows = |alignment| {
            let pattern = typed(PatternTileType::Rectangular, alignment);
            let line = origins(&pattern, [50.0, 10.0], [10.0, 10.0]);
            line.iter().map(|at| at[0]).collect::<Vec<_>>()
        };
        assert_eq!(rows(PatternAlignment::Start), [0.0, 20.0, 40.0]);
        assert_eq!(rows(PatternAlignment::Center), [0.0, 20.0, 40.0]);
        let pattern = typed(PatternTileType::Rectangular, PatternAlignment::Center);
        let line = origins(&pattern, [30.0, 10.0], [10.0, 10.0]);
        assert_eq!(line, [[10.0, 0.0]]);
        let pattern = typed(PatternTileType::Rectangular, PatternAlignment::End);
        let line = origins(&pattern, [45.0, 10.0], [10.0, 10.0]);
        assert_eq!(line, [[-5.0, 0.0], [15.0, 0.0], [35.0, 0.0]]);
    }

    #[test]
    fn hexagonal_tiles_shift_every_other_line() {
        let start = PatternAlignment::Start;
        let by_row = typed(PatternTileType::HorizontalHexagonal, start);
        assert_eq!(
            origins(&by_row, [30.0, 30.0], [10.0, 10.0]),
            [[0.0, 0.0], [20.0, 0.0], [10.0, 20.0]]
        );
        let by_column = typed(PatternTileType::VerticalHexagonal, start);
        assert_eq!(
            origins(&by_column, [30.0, 30.0], [10.0, 10.0]),
            [[0.0, 0.0], [0.0, 20.0], [20.0, 10.0]]
        );
    }

    #[test]
    fn the_umcode_dots_have_a_pitch_of_22_pixels() {
        let pattern = PatternPaint {
            spacing: [6.333_333_5; 2],
            ..typed(PatternTileType::Rectangular, PatternAlignment::Start)
        };
        let tiles = origins(&pattern, [390.0, 844.0], [3.0, 3.0]);
        assert_eq!(tiles.len(), 18 * 39);
        let [x, y] = tiles[tiles.len() - 1];
        assert!((x - 374.0).abs() < 1e-3 && (y - 836.0).abs() < 1e-3);
    }
}
