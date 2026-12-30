//! Pattern paints: the subtree of the source node, recorded once as the cell that repeats.
use std::collections::BTreeSet;
use std::sync::Arc;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, NodeId, NodeKind, NodeRecord, Paint, PaintKind, PatternAlignment,
    PatternPaint, PatternTileType, PatternWords, ResolvedView, Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence, resolve_root_occurrence};
use crate::raster::pattern_picture::PatternCell;
use crate::raster::resolve_occurrence_box;

use super::record_ctx::{RecordContext, SceneRemap};
use super::record_scene::record_node_subtree;
use super::{PaintCmd, PathFillRule, PathId, ResolvedPaint};

/// Tiles that overlap within one cell; without a negative gap there are at most three.
const MAX_TILES_OF_CELL: usize = 256;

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

    if let Some(message) = grid.difference(&pattern) {
        ctx.emit_diag("PaintApproximated", node_id, message.to_owned())?;
    }

    let painter = CellPainter {
        source: &source,
        stored_world,
        grid,
    };
    let Some(cell) = painter.record(ctx, node_id, &source_id)? else {
        return Ok(true);
    };
    let paint = ResolvedPaint::Pattern {
        cell: Arc::new(cell),
        start: grid.start(),
    };
    for &(path, fill_rule) in targets {
        ctx.builder.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint: paint.clone(),
            blend_mode: fill.blend_mode,
            opacity: fill.opacity.clamp(0.0, 1.0),
        })?;
    }
    Ok(true)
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

    /// Where the first cell begins in the node.
    fn start(self) -> [f64; 2] {
        [self.x.start, self.y.start]
    }

    /// The part that repeats, which has two lines if every other one is shifted.
    fn cell(self) -> [f64; 2] {
        let lines = |tile_type| {
            if self.tile_type == tile_type {
                2.0
            } else {
                1.0
            }
        };
        [
            self.x.pitch * lines(PatternTileType::VerticalHexagonal),
            self.y.pitch * lines(PatternTileType::HorizontalHexagonal),
        ]
    }

    /// What an export of Figma draws otherwise, or has not shown yet: a gap below nothing.
    fn difference(self, pattern: &PatternPaint) -> Option<&'static str> {
        /// Of a size that was scaled in f32.
        const SLACK: f64 = 1e-4;
        let is_whole = |side: f64| (side - side.round()).abs() < SLACK;
        let has_whole_tiles = self.scale == 1.0 || is_whole(self.x.size) && is_whole(self.y.size);
        let is_right = self.tile_type == PatternTileType::Rectangular
            && has_whole_tiles
            && pattern.spacing.iter().all(|&gap| gap >= 0.0);
        (!is_right).then_some(
            "a pattern that is shifted line by line, overlaps or has tiles of broken size differs from Figma at its edges",
        )
    }

    /// The same tiles counted from the corner of a cell.
    fn within_cell(self) -> Self {
        let at_corner = |axis: Axis| Axis { start: 0.0, ..axis };
        Self {
            x: at_corner(self.x),
            y: at_corner(self.y),
            ..self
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

struct CellPainter<'a> {
    source: &'a ResolvedOccurrence<'a>,
    /// Where the view places the source itself, when it lies on a resolved page.
    stored_world: Option<Transform2D>,
    grid: TileGrid,
}

impl CellPainter<'_> {
    /// Records one cell as a list of its own; `None` after a diagnostic.
    fn record(
        &self,
        ctx: &mut RecordContext<'_>,
        node_id: &str,
        source_id: &NodeId,
    ) -> DesignResult<Option<PatternCell>> {
        let size = self.grid.cell();
        let bounds = [0.0, 0.0, size[0] as f32, size[1] as f32];
        let tiles = self.grid.within_cell().origins(bounds);
        let tiles: Vec<_> = tiles.take(MAX_TILES_OF_CELL + 1).collect();
        if tiles.len() > MAX_TILES_OF_CELL {
            let message = format!(
                "pattern paint skipped: more than {MAX_TILES_OF_CELL} of its tiles overlap at one place"
            );
            ctx.emit_diag("PatternTileLimit", node_id, message)?;
            return Ok(None);
        }
        let mut inner = RecordContext::without_notes(ctx.inputs(), bounds, None)?;
        inner.pattern_sources.clone_from(&ctx.pattern_sources);
        inner.pattern_sources.push(source_id.clone());
        inner.page_remap = ctx.page_remap;
        for origin in tiles {
            self.record_tile(&mut inner, origin)?;
        }
        let list = inner.finish_layered();
        ctx.builder.uses_emoji_fonts |= list.uses_emoji_fonts();
        ctx.extend_diagnostics_dedup(&list.diagnostics, Some(node_id))?;
        let shorter_side = self.grid.x.size.min(self.grid.y.size);
        let cell = PatternCell::new(list, size, shorter_side, node_id.to_owned());
        Ok(Some(cell))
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
        let remap = self
            .stored_world
            .and_then(|stored| SceneRemap::between(stored, place));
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
            Some(place),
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
                roi_scene_bounds: bounds,
                ..
            }
            | PaintCmd::PushIsolatedLayer {
                bounds_hint: bounds,
                ..
            } => *bounds = None,
            _ => {}
        }
    }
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
        AkDesignDocument, BlendMode, BlurKernel, BlurLook, ColorRgba, DerivedTextData,
        DerivedTextGlyph, Effect, EffectKind, FigmaRounding, OccurrenceId, PreservedFigData,
        PropertyValue, RawBlobRef, TextData, UnknownPaintRaw, WireGuid,
    };
    use crate::kiwi::schema_table::try_default_fig_schema;
    use crate::limits::RequestMemoryBudget;
    use crate::raster::display_list::DisplayList;
    use crate::traits::AssetLookup;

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

    /// The only cell of a list and where the fill that repeats it lies.
    fn cell(list: &DisplayList) -> (&PatternCell, [f64; 2]) {
        let fills = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath { paint, .. } => Some(paint),
            _ => None,
        });
        let [ResolvedPaint::Pattern { cell, start }] = fills.collect::<Vec<_>>()[..] else {
            panic!("{:?}", list.commands);
        };
        (cell, *start)
    }

    /// Scale and position of every dot in the cell.
    fn dots(list: &DisplayList) -> Vec<(f32, f32, f32)> {
        let fills = cell(list).0.list().commands.iter();
        let fills = fills.filter_map(|cmd| match cmd {
            PaintCmd::FillPath { transform, .. } => {
                Some((transform.m00, transform.m02, transform.m12))
            }
            _ => None,
        });
        fills.collect()
    }

    struct NoAssets;

    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    #[test]
    fn the_picture_of_a_cell_is_drawn_anew_for_another_look() {
        let [mut frame, dot] = tile();
        frame.fills = vec![solid(0.2)];
        frame.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::InnerShadow {
                color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                offset_x: 0.0,
                offset_y: 0.0,
                radius: 3.0,
                spread: 0.0,
            },
            color_token: None,
        }];
        let nodes = vec![filled(pattern(2, [])), frame, dot];
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let budget = RequestMemoryBudget::default();
        let drawn = |kernel, dither| {
            let look = (FigmaRounding::Export, BlurLook { kernel, dither });
            let picture = cell(&list).0.picture(4.0, look, &NoAssets, &budget);
            picture.unwrap().image
        };
        let figma = drawn(BlurKernel::Tent, true);
        let smooth = drawn(BlurKernel::Gaussian, true);
        assert_ne!(figma, smooth);
        assert_ne!(smooth, drawn(BlurKernel::Gaussian, false));
        assert_eq!(figma, drawn(BlurKernel::Tent, true));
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
    fn a_fill_repeats_one_cell_with_the_source_in_its_corner() {
        let list = record(filled(pattern(2, [])), &ResolvedView::default());
        assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
        assert_eq!(command_tags(&list), ["begin", "fill", "end"]);
        let (cell, start) = cell(&list);
        assert_eq!((cell.size, start), ([20.0, 10.0], [0.0; 2]));
        assert_eq!(dots(&list), [(1.0, 1.0, 2.0)]);
    }

    #[test]
    fn opacity_and_blend_mode_are_those_of_the_fill() {
        let paint = Paint {
            opacity: 0.5,
            blend_mode: BlendMode::Multiply,
            ..pattern(2, [])
        };
        let list = record(filled(paint), &ResolvedView::default());
        let is_fill = |cmd: &PaintCmd| {
            matches!(
                cmd,
                PaintCmd::FillPath {
                    opacity: 0.5,
                    blend_mode: BlendMode::Multiply,
                    ..
                }
            )
        };
        assert!(list.commands.iter().any(is_fill), "{:?}", list.commands);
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
        assert_eq!(dots(&list), [(2.0, 2.0, 4.0)]);
        assert_eq!(cell(&list).0.size, [40.0, 20.0]);
        assert_eq!(codes(&list), [""; 0]);
    }

    /// The replays then look for the bounds themselves.
    #[test]
    fn no_layer_of_a_source_keeps_the_bounds_that_it_has_on_its_page() {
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
        let [frame, mut dot] = tile();
        dot.blend_mode = BlendMode::PassThrough;
        dot.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius: 2.0 },
            color_token: None,
        }];
        // Two paints, so that no closed form draws them.
        dot.fills.push(solid(0.2));
        let nodes = vec![filled(pattern(2, [])), frame, dot];
        let list = record_root(nodes, &resolved, "root");
        let layers = cell(&list).0.list().commands.iter();
        let hints = layers.filter_map(|cmd| match cmd {
            PaintCmd::PushIsolatedLayer { bounds_hint, .. } => Some(*bounds_hint),
            _ => None,
        });
        assert_eq!(hints.collect::<Vec<_>>(), [None]);
    }

    #[test]
    fn the_cell_of_a_node_far_out_on_the_page_matches_that_at_the_origin() {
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
            let near = record_at(0.25, -0.5);
            let [there, here] = [&far, &near].map(|list| {
                let transforms = list.commands.iter().filter_map(|cmd| match cmd {
                    PaintCmd::FillPath { transform, .. } => Some(*transform),
                    _ => None,
                });
                let (cell, start) = cell(list);
                (transforms.collect::<Vec<_>>(), start, &cell.list().commands)
            });
            assert_eq!(there, here);
            assert_eq!(dots(&far), [(1.0, 1.0, 2.0)]);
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
        let gap = PropertyValue::Float(-0.999);
        let gaps = property([("x", gap.clone()), ("y", gap)]);
        let heaped = ("patternSpacing", gaps);
        let none = ("scale", PropertyValue::Float(0.0));
        for (paint, code) in [
            (pattern(99, []), "PatternSourceMissing"),
            (pattern(2, [heaped]), "PatternTileLimit"),
            (pattern(2, [none]), "PatternSourceNotDrawable"),
        ] {
            let list = record(filled(paint), &ResolvedView::default());
            assert_eq!(codes(&list).last(), Some(&code));
            assert_eq!(command_tags(&list), ["begin", "end"], "{code}");
        }

        let mut paint = pattern(2, []);
        paint.kind = PaintKind::Pattern {
            raw: UnknownPaintRaw::default(),
        };
        let list = record(filled(paint), &ResolvedView::default());
        assert_eq!(codes(&list), ["UnsupportedPaintDiagnostic"]);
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
    fn the_cell_keeps_the_glyph_run_of_its_text() {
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
            let cell = cell(&list).0.list();
            let is_fill = |at: &usize| matches!(cell.commands[*at], PaintCmd::FillPath { .. });
            let fills: Vec<usize> = (0..cell.commands.len()).filter(is_fill).collect();
            let runs: Vec<_> = cell.glyph_runs().iter().map(|run| run.commands()).collect();
            assert_eq!(fills.len(), 2);
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0], fills[0]..fills[1] + 1);
        }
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
        grid.origins(bounds).collect()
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
    fn a_cell_of_shifted_lines_holds_two_of_them() {
        let start = PatternAlignment::Start;
        let tiles = |tile_type, spacing| {
            let pattern = PatternPaint {
                spacing,
                ..typed(tile_type, start)
            };
            let grid = TileGrid::new(&pattern, [30.0; 2], [10.0; 2]).unwrap();
            let [width, height] = grid.cell();
            let found = grid
                .within_cell()
                .origins([0.0, 0.0, width as f32, height as f32]);
            (grid.cell(), found.collect::<Vec<_>>())
        };
        // The lower line begins with half a tile, whose other half closes it.
        let by_row = tiles(PatternTileType::HorizontalHexagonal, [0.0; 2]);
        let expected = vec![[0.0, 0.0], [-5.0, 10.0], [5.0, 10.0]];
        assert_eq!(by_row, ([10.0, 20.0], expected));
        let by_column = tiles(PatternTileType::VerticalHexagonal, [1.0; 2]);
        assert_eq!(by_column, ([40.0, 20.0], vec![[0.0, 0.0], [20.0, 10.0]]));
    }

    /// Cells `pt-*` and `pv-*` of Figma's third export.
    #[test]
    fn only_patterns_that_differ_from_figma_are_reported() {
        let start = typed(PatternTileType::Rectangular, PatternAlignment::Start);
        let scaled = |scaling_factor| PatternPaint {
            scaling_factor,
            ..start
        };
        let is_reported = |pattern: PatternPaint| {
            let grid = TileGrid::new(&pattern, [96.0; 2], [12.0, 14.0]).unwrap();
            grid.difference(&pattern).is_some()
        };
        for right in [
            scaled(1.0),
            scaled(1.5),
            typed(PatternTileType::Rectangular, PatternAlignment::Center),
            typed(PatternTileType::Rectangular, PatternAlignment::End),
        ] {
            assert!(!is_reported(right), "{right:?}");
        }
        for wrong in [
            scaled(1.7),
            typed(
                PatternTileType::HorizontalHexagonal,
                PatternAlignment::Start,
            ),
            typed(PatternTileType::VerticalHexagonal, PatternAlignment::Start),
            PatternPaint {
                spacing: [-0.5, 0.0],
                ..start
            },
        ] {
            assert!(is_reported(wrong), "{wrong:?}");
        }
    }

    #[test]
    fn the_umcode_dots_have_a_pitch_of_22_pixels() {
        let pattern = PatternPaint {
            spacing: [6.333_333_5; 2],
            ..typed(PatternTileType::Rectangular, PatternAlignment::Start)
        };
        let grid = TileGrid::new(&pattern, [390.0, 844.0], [3.0, 3.0]).unwrap();
        assert!(grid.cell().iter().all(|side| (side - 22.0).abs() < 1e-5));
        assert_eq!(grid.difference(&pattern), None);
    }
}
