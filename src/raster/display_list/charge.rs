use super::{
    BgBlurSpec, BooleanExpr, BooleanId, PaintCmd, PathData, ProgressiveBlurSpec, ResolvedPaint,
    TextureSpec,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

const MIN_ARENA_CAPACITY: usize = 16;

/// Arena element that owns heap memory beyond its inline slot.
pub(super) trait ArenaItem {
    fn compact(&mut self);
    fn owned_heap_bytes(&self) -> Option<usize>;
}

impl ArenaItem for (u32, ProgressiveBlurSpec) {
    fn compact(&mut self) {}

    fn owned_heap_bytes(&self) -> Option<usize> {
        Some(0)
    }
}

impl ArenaItem for ((u32, u32), ProgressiveBlurSpec) {
    fn compact(&mut self) {}

    fn owned_heap_bytes(&self) -> Option<usize> {
        Some(0)
    }
}

impl ArenaItem for (BooleanId, [f32; 2]) {
    fn compact(&mut self) {}

    fn owned_heap_bytes(&self) -> Option<usize> {
        Some(0)
    }
}

impl ArenaItem for (u32, TextureSpec) {
    fn compact(&mut self) {}

    fn owned_heap_bytes(&self) -> Option<usize> {
        Some(0)
    }
}

impl ArenaItem for PathData {
    fn compact(&mut self) {
        self.verbs.shrink_to_fit();
        self.points.shrink_to_fit();
    }

    fn owned_heap_bytes(&self) -> Option<usize> {
        self.heap_bytes()
    }
}

impl ArenaItem for BooleanExpr {
    fn compact(&mut self) {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if let BooleanExpr::Combine { children, .. } = node {
                children.shrink_to_fit();
                stack.extend(children.iter_mut());
            }
        }
    }

    fn owned_heap_bytes(&self) -> Option<usize> {
        let mut total = 0_usize;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if let BooleanExpr::Combine { children, .. } = node {
                total = total.checked_add(slot_bytes::<BooleanExpr>(children.capacity())?)?;
                stack.extend(children.iter());
            }
        }
        Some(total)
    }
}

impl ArenaItem for ResolvedPaint {
    fn compact(&mut self) {
        match self {
            ResolvedPaint::Image {
                asset_hash,
                node_id,
                ..
            } => {
                asset_hash.shrink_to_fit();
                node_id.shrink_to_fit();
            }
            ResolvedPaint::Solid(_)
            | ResolvedPaint::Constant(_)
            | ResolvedPaint::LinearGradient { .. }
            | ResolvedPaint::RadialGradient { .. }
            | ResolvedPaint::AngularGradient { .. }
            | ResolvedPaint::DiamondGradient { .. }
            | ResolvedPaint::Pattern { .. } => {}
        }
    }

    fn owned_heap_bytes(&self) -> Option<usize> {
        match self {
            ResolvedPaint::Image {
                asset_hash,
                node_id,
                ..
            } => asset_hash.capacity().checked_add(node_id.capacity()),
            ResolvedPaint::Solid(_)
            | ResolvedPaint::Constant(_)
            | ResolvedPaint::LinearGradient { .. }
            | ResolvedPaint::RadialGradient { .. }
            | ResolvedPaint::AngularGradient { .. }
            | ResolvedPaint::DiamondGradient { .. }
            | ResolvedPaint::Pattern { .. } => Some(0),
        }
    }
}

impl ArenaItem for PaintCmd {
    fn compact(&mut self) {
        match self {
            PaintCmd::FillPath { paint, .. }
            | PaintCmd::FillBoolean { paint, .. }
            | PaintCmd::StrokeBoolean { paint, .. } => paint.compact(),
            PaintCmd::StrokePath { stroke, paint, .. } => {
                stroke.dash_pattern.shrink_to_fit();
                paint.compact();
            }
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs.shrink_to_fit(),
            PaintCmd::DrawSvgIcon { tinted_svg, .. } => tinted_svg.shrink_to_fit(),
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DropShadow { .. }
            | PaintCmd::InnerShadow { .. }
            | PaintCmd::DrawInlineImage { .. } => {}
        }
    }

    fn owned_heap_bytes(&self) -> Option<usize> {
        match self {
            PaintCmd::FillPath { paint, .. }
            | PaintCmd::FillBoolean { paint, .. }
            | PaintCmd::StrokeBoolean { paint, .. } => paint.owned_heap_bytes(),
            PaintCmd::StrokePath { stroke, paint, .. } => {
                slot_bytes::<f32>(stroke.dash_pattern.capacity())?
                    .checked_add(paint.owned_heap_bytes()?)
            }
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
                slot_bytes::<BgBlurSpec>(bg_blurs.capacity())
            }
            PaintCmd::DrawSvgIcon { tinted_svg, .. } => Some(tinted_svg.capacity()),
            // Clones share the pixels, but every command is charged for all of them.
            PaintCmd::DrawInlineImage { image, .. } => Some(image.rgba().len()),
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DropShadow { .. }
            | PaintCmd::InnerShadow { .. } => Some(0),
        }
    }
}

impl ArenaItem for CapabilityDiagnostic {
    fn compact(&mut self) {
        self.code.shrink_to_fit();
        self.message.shrink_to_fit();
        if let Some(node_id) = &mut self.node_id {
            node_id.shrink_to_fit();
        }
    }

    fn owned_heap_bytes(&self) -> Option<usize> {
        self.code
            .capacity()
            .checked_add(self.message.capacity())?
            .checked_add(self.node_id.as_ref().map_or(0, String::capacity))
    }
}

pub(super) fn slot_bytes<T>(slots: usize) -> Option<usize> {
    slots.checked_mul(size_of::<T>())
}

pub(super) fn budget_overflow_err(budget: &RequestMemoryBudget) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    }
}

// Grows by 1/8 rather than doubling so growth slack stays small against the request budget.
fn next_capacity(needed: usize, capacity: usize) -> Option<usize> {
    if needed <= capacity {
        return Some(capacity);
    }
    let grown = capacity.checked_add(capacity / 8)?;
    Some(needed.max(grown).max(MIN_ARENA_CAPACITY))
}

/// Charges `inner_heap` plus any slot growth, then makes room for `add` more elements.
pub(super) fn reserve_charged<T>(
    arena: &mut Vec<T>,
    add: usize,
    inner_heap: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let overflow = || budget_overflow_err(budget);
    let old_cap = arena.capacity();
    let old_bytes = reservation.bytes();
    let next_cap = arena
        .len()
        .checked_add(add)
        .and_then(|needed| next_capacity(needed, old_cap))
        .ok_or_else(overflow)?;
    let charged = next_cap
        .checked_sub(old_cap)
        .and_then(slot_bytes::<T>)
        .and_then(|bytes| bytes.checked_add(inner_heap))
        .and_then(|bytes| bytes.checked_add(old_bytes))
        .ok_or_else(overflow)?;
    reservation.resize(charged)?;
    if next_cap == old_cap {
        return Ok(());
    }
    arena.reserve_exact(next_cap.saturating_sub(arena.len()));
    let excess = arena.capacity().saturating_sub(next_cap);
    let settled = slot_bytes::<T>(excess)
        .and_then(|bytes| bytes.checked_add(charged))
        .ok_or_else(overflow)
        .and_then(|bytes| reservation.resize(bytes));
    if let Err(err) = settled {
        roll_back(arena, old_cap, old_bytes, reservation)?;
        return Err(err);
    }
    Ok(())
}

pub(super) fn roll_back<T>(
    arena: &mut Vec<T>,
    old_cap: usize,
    old_bytes: usize,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    arena.shrink_to(old_cap);
    reservation.resize(old_bytes)
}

pub(super) fn push_charged<T: ArenaItem>(
    arena: &mut Vec<T>,
    mut item: T,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    item.compact();
    let inner_heap = item
        .owned_heap_bytes()
        .ok_or_else(|| budget_overflow_err(budget))?;
    reserve_charged(arena, 1, inner_heap, budget, reservation)?;
    arena.push(item);
    Ok(())
}

/// Drops growth slack and returns the slot bytes that were freed.
pub(super) fn shrink_arena<T>(arena: &mut Vec<T>) -> Option<usize> {
    let old_cap = arena.capacity();
    arena.shrink_to_fit();
    slot_bytes::<T>(old_cap.checked_sub(arena.capacity())?)
}

pub(super) fn release_freed(
    freed: &[Option<usize>],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let live = freed
        .iter()
        .try_fold(reservation.bytes(), |live, bytes| {
            live.checked_sub((*bytes)?)
        })
        .ok_or_else(|| budget_overflow_err(budget))?;
    reservation.resize(live)
}

#[cfg(test)]
mod tests {
    use super::super::{
        DisplayList, DisplayListBuilder, FadingFill, GlyphRun, InlineImage, PackedGradientStop,
        PathFillRule, PathId, PathVerb, RoundedOutline, StrokeSpec,
    };
    use super::*;
    use crate::ir::{
        BlendMode, BooleanOp, ColorRgba, CornerRadii, ImageScaleMode, MaskKind, StrokeAlign,
        StrokeCap, StrokeJoin, Transform2D,
    };

    const ID: Transform2D = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    };

    fn slack_vec<T>(items: impl IntoIterator<Item = T>) -> Vec<T> {
        let mut out = Vec::with_capacity(100);
        out.extend(items);
        out
    }

    fn slack_str(text: &str) -> String {
        let mut out = String::with_capacity(100);
        out.push_str(text);
        out
    }

    fn vec_bytes<T>(v: &Vec<T>) -> usize {
        v.capacity() * size_of::<T>()
    }

    fn expr_bytes(expr: &BooleanExpr) -> usize {
        match expr {
            BooleanExpr::Leaf { .. } => 0,
            BooleanExpr::Combine { children, .. } => {
                vec_bytes(children) + children.iter().map(expr_bytes).sum::<usize>()
            }
        }
    }

    fn paint_bytes(paint: &ResolvedPaint) -> usize {
        match paint {
            ResolvedPaint::Image {
                asset_hash,
                node_id,
                ..
            } => asset_hash.capacity() + node_id.capacity(),
            _ => 0,
        }
    }

    fn cmd_bytes(cmd: &PaintCmd) -> usize {
        match cmd {
            PaintCmd::StrokePath { stroke, paint, .. } => {
                vec_bytes(&stroke.dash_pattern) + paint_bytes(paint)
            }
            PaintCmd::FillPath { paint, .. }
            | PaintCmd::FillBoolean { paint, .. }
            | PaintCmd::StrokeBoolean { paint, .. } => paint_bytes(paint),
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => vec_bytes(bg_blurs),
            PaintCmd::DrawSvgIcon { tinted_svg, .. } => tinted_svg.capacity(),
            PaintCmd::DrawInlineImage { image, .. } => image.rgba().len(),
            _ => 0,
        }
    }

    type ByPath<T> = Vec<(PathId, T)>;

    fn arena_capacity_bytes(
        paths: &Vec<PathData>,
        stops: &Vec<PackedGradientStop>,
        booleans: &Vec<BooleanExpr>,
        commands: &Vec<PaintCmd>,
        glyph_runs: &Vec<GlyphRun>,
        (rounded_rects, fading_fills): (&ByPath<RoundedOutline>, &ByPath<FadingFill>),
        diagnostics: &Vec<CapabilityDiagnostic>,
    ) -> usize {
        let path_heap: usize = paths
            .iter()
            .map(|p| vec_bytes(&p.verbs) + vec_bytes(&p.points))
            .sum();
        let diag_heap: usize = diagnostics
            .iter()
            .map(|d| {
                let node_id = d.node_id.as_ref().map_or(0, String::capacity);
                d.code.capacity() + d.message.capacity() + node_id
            })
            .sum();
        let fading_heap: usize = fading_fills
            .iter()
            .map(|(_, fill)| fill.owned_heap_bytes().unwrap_or(0))
            .sum();
        vec_bytes(paths)
            + vec_bytes(stops)
            + vec_bytes(booleans)
            + vec_bytes(commands)
            + vec_bytes(glyph_runs)
            + vec_bytes(rounded_rects)
            + vec_bytes(fading_fills)
            + vec_bytes(diagnostics)
            + path_heap
            + diag_heap
            + fading_heap
            + booleans.iter().map(expr_bytes).sum::<usize>()
            + commands.iter().map(cmd_bytes).sum::<usize>()
    }

    fn live_allocated_capacity_bytes(dl: &DisplayList) -> usize {
        arena_capacity_bytes(
            &dl.paths,
            &dl.gradient_stops,
            &dl.booleans,
            &dl.commands,
            &dl.glyph_runs,
            (&dl.rounded_rects, &dl.fading_fills),
            &dl.diagnostics,
        )
    }

    fn assert_builder_covers_live(b: &DisplayListBuilder) {
        let live = vec_bytes(&b.saved_open_clips)
            + arena_capacity_bytes(
                &b.paths,
                &b.gradient_stops,
                &b.booleans,
                &b.commands,
                &b.glyph_runs,
                (&b.rounded_rects, &b.fading_fills),
                &b.diagnostics,
            );
        let reserved = b.reserved_bytes();
        assert!(reserved >= live, "reserved {reserved} < live {live}");
    }

    fn builder(limit: usize) -> (DisplayListBuilder, RequestMemoryBudget) {
        let budget = RequestMemoryBudget::new(limit);
        let b = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
        (b, budget)
    }

    fn fill(paint: ResolvedPaint) -> PaintCmd {
        PaintCmd::FillPath {
            path: PathId(0),
            fill_rule: PathFillRule::NonZero,
            transform: ID,
            node_size: [1.0, 1.0],
            paint,
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        }
    }

    fn solid() -> ResolvedPaint {
        ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 1.0))
    }

    fn image() -> ResolvedPaint {
        ResolvedPaint::Image {
            asset_hash: slack_str("hash"),
            node_id: slack_str("node"),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        }
    }

    fn inline(image: InlineImage) -> PaintCmd {
        PaintCmd::DrawInlineImage {
            image,
            transform: ID,
            node_size: [1.0, 1.0],
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        }
    }

    fn isolated_layer(bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
        PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs,
            bounds_hint: None,
        }
    }

    fn clip() -> PaintCmd {
        PaintCmd::PushClip {
            path: PathId(0),
            fill_rule: PathFillRule::NonZero,
            transform: ID,
            inverted: false,
        }
    }

    #[test]
    fn next_capacity_grows_by_an_eighth_and_checks_overflow() {
        assert_eq!(next_capacity(1, 0), Some(16));
        assert_eq!(next_capacity(16, 16), Some(16));
        assert_eq!(next_capacity(17, 16), Some(18));
        assert_eq!(next_capacity(801, 800), Some(900));
        assert_eq!(next_capacity(5_000, 800), Some(5_000));
        assert_eq!(next_capacity(usize::MAX, usize::MAX - 1), None);
    }

    #[test]
    fn reservation_covers_live_capacity_for_4098_commands() {
        let (mut b, budget) = builder(16 * 1024 * 1024);
        let begin = b.begin_subtree(None).unwrap();
        for _ in 0..4_096 {
            b.push_cmd(fill(solid())).unwrap();
            // Runs of one command each, the most a list can hold.
            b.mark_glyph(b.commands.len()).unwrap();
            assert_builder_covers_live(&b);
        }
        b.end_subtree(begin).unwrap();
        assert_builder_covers_live(&b);

        let dl = b.finish();
        assert_eq!((dl.commands.len(), dl.glyph_runs.len()), (4_098, 4_096));
        assert!(dl.diagnostics.is_empty());
        let live = live_allocated_capacity_bytes(&dl);
        assert!(dl.reserved_bytes() >= live);
        assert_eq!(dl.reserved_bytes(), live);
        assert_eq!(budget.current_bytes(), live);
        drop(dl);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn reservation_covers_every_inner_owned_type_with_excess_capacity() {
        let (mut b, budget) = builder(1024 * 1024);
        b.push_path(PathData {
            verbs: slack_vec([PathVerb::MoveTo, PathVerb::LineTo]),
            points: slack_vec([[0.0, 0.0], [1.0, 1.0]]),
            bounds: [0.0, 0.0, 1.0, 1.0],
        })
        .unwrap();
        assert_builder_covers_live(&b);
        let rounded = RoundedOutline::new([4.0, 2.0], CornerRadii::uniform(1.0), 0.0);
        let outline = rounded.and_then(|r| r.path()).unwrap();
        let outline = PathData::from_tiny_skia_path(&outline);
        b.push_rounded_path(outline, rounded).unwrap();
        assert_builder_covers_live(&b);

        let stop = PackedGradientStop {
            position: 0.5,
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
        };
        b.push_stops(slack_vec([stop, stop])).unwrap();
        assert_builder_covers_live(&b);

        let leaf = || BooleanExpr::Leaf {
            path: PathId(0),
            fill_rule: PathFillRule::NonZero,
            transform: ID,
        };
        let inner = BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: slack_vec([leaf(), leaf()]),
        };
        b.push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Subtract,
            children: slack_vec([leaf(), inner]),
        })
        .unwrap();
        assert_builder_covers_live(&b);

        let blur = BgBlurSpec {
            path: PathId(0),
            fill_rule: PathFillRule::NonZero,
            transform: ID,
            radius: 2.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        };
        let stroke = StrokeSpec {
            weight: 1.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: slack_vec([4.0, 2.0]),
            dash_offset: 0.0,
            ring: None,
            open_shape: false,
            svg_hairline_compat: false,
        };
        let pixels = InlineImage::new(5, 3, vec![255; 60]).unwrap();
        let commands = [
            isolated_layer(slack_vec([blur, blur])),
            fill(image()),
            PaintCmd::StrokePath {
                path: PathId(0),
                fill_rule: PathFillRule::NonZero,
                transform: ID,
                node_size: [1.0, 1.0],
                stroke,
                paint: image(),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::DrawSvgIcon {
                tinted_svg: slack_str("<svg/>"),
                transform: ID,
                svg_size: [1.0, 1.0],
                node_size: [1.0, 1.0],
            },
            inline(pixels.clone()),
            inline(pixels),
            PaintCmd::PopIsolatedLayer,
        ];
        for cmd in commands {
            let is_inline = matches!(cmd, PaintCmd::DrawInlineImage { .. });
            let (reserved, slots) = (b.reserved_bytes(), b.commands.capacity());
            b.push_cmd(cmd).unwrap();
            assert_builder_covers_live(&b);
            if is_inline {
                assert_eq!(b.commands.capacity(), slots);
                assert_eq!(b.reserved_bytes(), reserved + 60);
            }
        }
        b.push_diagnostic_dedup(CapabilityDiagnostic {
            code: slack_str("code"),
            node_id: Some(slack_str("n1")),
            message: slack_str("message"),
        })
        .unwrap();
        assert_builder_covers_live(&b);

        let dl = b.finish();
        assert_eq!(dl.diagnostics.len(), 1);
        assert!(dl.paths[0].verbs.capacity() < 100 && dl.paths[0].points.capacity() < 100);
        let live = live_allocated_capacity_bytes(&dl);
        assert_eq!(dl.reserved_bytes(), live);
        assert_eq!(budget.current_bytes(), live);
    }

    #[test]
    fn failed_growth_leaves_builder_and_reservation_unchanged() {
        let full = 16 * size_of::<PaintCmd>();
        let (mut b, budget) = builder(full);
        for _ in 0..16 {
            b.push_cmd(PaintCmd::EndSubtree).unwrap();
        }
        assert!(b.push_cmd(PaintCmd::EndSubtree).is_err());
        assert_eq!((b.commands.len(), b.commands.capacity()), (16, 16));
        assert_eq!(b.reserved_bytes(), full);
        assert_eq!(budget.current_bytes(), full);

        // Room for the saved-clip stack but not for the command arena.
        let (mut b, budget) = builder(16 * size_of::<usize>());
        assert!(b.push_cmd(isolated_layer(Vec::new())).is_err());
        assert_eq!(b.saved_open_clips.capacity(), 0);
        assert_eq!(b.commands.capacity(), 0);
        assert_eq!(budget.current_bytes(), 0);
        assert!(budget.peak_bytes() > 0);
    }

    #[test]
    fn has_active_clip_follows_the_current_surface() {
        let (mut b, _budget) = builder(1024 * 1024);
        let mut step = |cmd: PaintCmd, expected: bool| {
            let label = format!("{cmd:?}");
            b.push_cmd(cmd).unwrap();
            assert_eq!(b.has_active_clip(), expected, "after {label}");
            assert_builder_covers_live(&b);
        };
        let pixel = InlineImage::new(1, 1, vec![0; 4]).unwrap();
        step(PaintCmd::EndSubtree, false);
        step(inline(pixel.clone()), false);
        step(clip(), true);
        step(inline(pixel), true);
        step(isolated_layer(Vec::new()), false);
        step(clip(), true);
        step(PaintCmd::PopClip, false);
        step(PaintCmd::PopIsolatedLayer, true);
        step(
            PaintCmd::PushPassThroughLayer {
                opacity: 0.5,
                roi_scene_bounds: None,
            },
            false,
        );
        step(PaintCmd::PopPassThroughLayer, true);
        step(
            PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            },
            false,
        );
        step(clip(), true);
        step(PaintCmd::BeginMaskContent, false);
        step(clip(), true);
        step(PaintCmd::PopClip, false);
        step(PaintCmd::PopMaskGroup, true);
        step(PaintCmd::PopClip, false);

        let dl = b.finish();
        assert_eq!(dl.reserved_bytes(), live_allocated_capacity_bytes(&dl));
    }
}
