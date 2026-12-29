//! What Figma draws once more behind a glass: the commands below it that touch its box, without any background blur.

use std::collections::BTreeMap;
use std::ops::Range;

use super::{
    BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathData,
    PathFillRule, PathId, ResolvedPaint,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;

/// Farthest that the fill of a frame lies within its outline, under an opaque inside stroke.
const FILL_INSET: f32 = 0.51;
/// What a shadow may lie beyond a glass by the rounding of its box alone.
const SHADOW_SLIVER: f64 = 1e-3;

/// What Figma draws behind a glass.
pub(in crate::raster) struct Backdrop {
    /// All that is drawn straight on the canvas.
    pub(in crate::raster) below: DisplayList,
    /// The content of the outermost frame around the glass that clips to round corners, a layer over the rest; its fill belongs to that.
    pub(in crate::raster) inside: Option<DisplayList>,
    /// The same without a ground and in one list, as the cells beside the box of the glass show it: only what lies in the box in part, but not cut by it. In a round clip a wider box cuts it.
    pub(in crate::raster) beyond: DisplayList,
}

/// The box that cuts what lies beside a glass in a round clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::raster) struct Cut {
    /// In the scene.
    pub(in crate::raster) bounds: [f32; 4],
    /// Whether its left, upper, right and lower side cut the content of the clip too, and not only what lies around that.
    pub(in crate::raster) is_closed: [bool; 4],
    /// Whether black lies beyond a side; else nothing does.
    pub(in crate::raster) is_black: [bool; 4],
}

impl Cut {
    /// Around the glass `seen` of the scene, `gap` wider; `is_tie` says of each side whether it lies halfway between two places of the grid.
    ///
    /// The content is cut only where a drop shadow of the clipping frame reaches beyond the side. Read from the cells `h-base`, `h-shadow` and `r-315-plain` of oracle7; without a shadow they show the content beyond the clip.
    /// Black is read from the dialogs of sds, whose sides are all ties. Without a shadow it needs layers below the exported frame (`has_ground`), as 522:11573 has them and `r-315-plain` has not. Open: along some of them Figma changes between black and clear, and not alike in two screens with the same boxes.
    pub(in crate::raster) fn around(
        seen: [f64; 4],
        gap: [f64; 2],
        is_tie: [bool; 4],
        shadow: Option<[f32; 4]>,
        has_ground: bool,
    ) -> Self {
        let outward = [-1.0, -1.0, 1.0, 1.0];
        let is_closed = [0, 1, 2, 3].map(|side: usize| {
            shadow.is_some_and(|shadow| {
                (f64::from(shadow[side]) - seen[side]) * outward[side] > SHADOW_SLIVER
            })
        });
        Self {
            bounds: [0, 1, 2, 3]
                .map(|side: usize| (seen[side] + outward[side] * gap[side % 2]) as f32),
            is_closed,
            is_black: [0, 1, 2, 3]
                .map(|side: usize| (is_closed[side] || has_ground) && is_tie[side]),
        }
    }

    /// The box that cuts the content of the clip, as wide as `area` where it is open.
    fn of_content(&self, area: [f32; 4]) -> [f32; 4] {
        [0, 1, 2, 3].map(|side: usize| {
            if self.is_closed[side] {
                self.bounds[side]
            } else {
                area[side]
            }
        })
    }
}

/// Where a command has to draw to count; Figma leaves out what only touches the box of a glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::raster) enum Reach {
    /// Within the box.
    Box,
    /// Within the box and beside it as well.
    Edge,
}

impl DisplayList {
    /// The canvas below the command `end` in `area` of the scene over the colour `ground`; `touches` says whether a command of a list may draw in the box of the glass or across its edge, and `splits` whether the content of a round clip is wanted apart. `cut` is for what lies beyond.
    ///
    /// The page of an export is no ground for an upright glass: read from the cells `ga-clip-same`, `ga-shorter4` and `ce2-child-same`, where Figma keeps the alpha of the glass beside its content.
    ///
    /// Of the layers that are still open only the opacity counts, and their clips are left to the caller: Figma does not cut what it blurs to round corners, so the fill of such a frame has square ones here. Background blurs are left out, because Figma sees the fill of a lower glass but not its blur.
    pub(in crate::raster) fn backdrop(
        &self,
        end: usize,
        area: [f32; 4],
        ground: Option<ColorRgba>,
        (splits, cut): (bool, Option<Cut>),
        budget: &RequestMemoryBudget,
        mut touches: impl FnMut(&Self, &PaintCmd, Reach) -> bool,
    ) -> DesignResult<Backdrop> {
        let builder = || DisplayListBuilder::new(self.crop_bounds, None, budget.clone());
        let mut below = builder()?;
        if let Some(ground) = ground {
            push_ground(&mut below, area, ground)?;
        }
        if let Some(underlay) = self.underlay.as_deref() {
            let all = underlay.commands.len();
            Copier::new(underlay, &mut below)
                .copy(0..all, all, &mut |cmd| touches(underlay, cmd, Reach::Box))?;
        }
        let split = self.commands.get(..end).filter(|_| splits);
        let split = split.and_then(|commands| self.outermost_round_clip(commands));
        let start = split.unwrap_or(end);
        Copier::new(self, &mut below)
            .copy(0..start, end, &mut |cmd| touches(self, cmd, Reach::Box))?;
        let mut inside = builder()?;
        Copier::new(self, &mut inside)
            .copy(start..end, end, &mut |cmd| touches(self, cmd, Reach::Box))?;
        let inside = inside.finish();
        let mut beyond = builder()?;
        for side in 0..4 {
            if let Some(cut) = cut.filter(|cut| cut.is_black[side]) {
                let mut strip = area;
                strip[(side + 2) % 4] = cut.bounds[side];
                push_ground(&mut beyond, strip, ColorRgba::new(0.0, 0.0, 0.0, 1.0))?;
            }
        }
        let content = cut.and_then(|cut| {
            let start = self.outermost_round_clip(self.commands.get(..end)?)?;
            Some((start, cut.of_content(area)))
        });
        let cut = cut.map(|cut| cut.bounds);
        self.fill_endlessly(&mut beyond, end, area)?;
        if let Some(underlay) = self.underlay.as_deref() {
            let all = underlay.commands.len();
            let mut copier = Copier::new(underlay, &mut beyond);
            copier.cut = cut;
            copier.copy(0..all, all, &mut |cmd| touches(underlay, cmd, Reach::Edge))?;
        }
        let parts = match content {
            Some((start, wide)) => [Some((0..start, cut)), Some((start..end, Some(wide)))],
            None => [Some((0..end, cut)), None],
        };
        for (range, cut) in parts.into_iter().flatten() {
            let mut copier = Copier::new(self, &mut beyond);
            (copier.endless, copier.cut) = (Some(area), cut);
            copier.copy(range, end, &mut |cmd| touches(self, cmd, Reach::Edge))?;
        }
        Ok(Backdrop {
            below: below.finish(),
            inside: (!inside.commands.is_empty()).then_some(inside),
            beyond: beyond.finish(),
        })
    }

    /// Backdrop for a `GLASS` effect: all commands below `end` touching `area` (content outside the glass box included), without background blurs, lower glass effects, or the export's page background.
    pub(in crate::raster) fn glass_backdrop(
        &self,
        end: usize,
        area: [f32; 4],
        ground: Option<ColorRgba>,
        budget: &RequestMemoryBudget,
        mut touches: impl FnMut(&Self, &PaintCmd) -> bool,
    ) -> DesignResult<DisplayList> {
        let mut below = DisplayListBuilder::new(self.crop_bounds, None, budget.clone())?;
        if let Some(bg) = ground.filter(|c| c.a > 0.0) {
            push_ground(&mut below, area, bg)?;
        }
        if let Some(underlay) = self.underlay.as_deref() {
            let all = underlay.commands.len();
            Copier::new(underlay, &mut below)
                .copy(0..all, all, &mut |cmd| touches(underlay, cmd))?;
        }
        Copier::new(self, &mut below).copy(0..end, end, &mut |cmd| touches(self, cmd))?;
        Ok(below.finish())
    }

    /// The solid fills of the exported node, if the glass is not that itself: they go on beside it.
    fn fill_endlessly(
        &self,
        builder: &mut DisplayListBuilder,
        end: usize,
        area: [f32; 4],
    ) -> DesignResult<()> {
        let commands = self.commands.get(..end).unwrap_or_default();
        let Some((PaintCmd::BeginSubtree { .. }, own)) = commands.split_first() else {
            return Ok(());
        };
        let is_own = |cmd: &&PaintCmd| {
            !matches!(
                cmd,
                PaintCmd::BeginSubtree { .. } | PaintCmd::PushClip { .. }
            )
        };
        for cmd in own.iter().take_while(is_own) {
            if let PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(_),
                ..
            } = cmd
            {
                let mut new = cmd.clone();
                if let PaintCmd::FillPath {
                    path, transform, ..
                } = &mut new
                {
                    *path = builder.push_path(PathData::rect(area))?;
                    *transform = Transform2D::identity();
                }
                builder.push_cmd(new)?;
            }
        }
        Ok(())
    }

    /// The first clip to round corners that `commands` leave open.
    fn outermost_round_clip(&self, commands: &[PaintCmd]) -> Option<usize> {
        open_at_end(commands).into_iter().find_map(|open| {
            let Open::Clip(at) = open else {
                return None;
            };
            let PaintCmd::PushClip {
                path,
                inverted: false,
                ..
            } = commands.get(at)?
            else {
                return None;
            };
            self.rounded_rect(*path).map(|_| at)
        })
    }
}

/// A push that is not closed before the end of what is copied.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Open {
    Clip(usize),
    /// Another push, or the source of a mask from its push to the start of the content.
    Skipped {
        from: usize,
        to: usize,
    },
}

/// Copies commands of one list into another one, with the paths, stops and Booleans they name.
struct Copier<'l, 'b> {
    list: &'l DisplayList,
    builder: &'b mut DisplayListBuilder,
    paths: BTreeMap<u32, PathId>,
    booleans: BTreeMap<u32, BooleanId>,
    /// What the fills of the frames whose clips are still open fill instead of their boxes.
    endless: Option<[f32; 4]>,
    /// The box that cuts all but such fills.
    cut: Option<[f32; 4]>,
    is_cut_open: bool,
}

impl<'l, 'b> Copier<'l, 'b> {
    fn new(list: &'l DisplayList, builder: &'b mut DisplayListBuilder) -> Self {
        Self {
            list,
            builder,
            paths: BTreeMap::new(),
            booleans: BTreeMap::new(),
            endless: None,
            cut: None,
            is_cut_open: false,
        }
    }

    /// Copies the commands from `range` of a backdrop that ends at `below`.
    fn copy(
        mut self,
        range: Range<usize>,
        below: usize,
        touches: &mut impl FnMut(&PaintCmd) -> bool,
    ) -> DesignResult<()> {
        let list = self.list;
        let end = range.end;
        let commands = list.commands.get(..below).ok_or_else(|| {
            DesignError::Internal(format!("a backdrop ends beyond its list, at {below}"))
        })?;
        // Also what opens behind the range, because the fill of its frame comes before.
        let open = open_at_end(commands);
        // Where the faded groups that are still open begin in the new list; what lies in one fades.
        let mut faded: Vec<usize> = Vec::new();
        for cmd in open.iter().filter_map(|open| match *open {
            Open::Skipped { from, .. } if from < range.start => commands.get(from),
            _ => None,
        }) {
            self.push_faded(cmd, &mut faded)?;
        }
        // Places of the pushes in the new list, and whether what lies in them is blurred together.
        let mut pushed: Vec<(usize, bool)> = Vec::new();
        let mut at = range.start;
        while let Some(cmd) = commands.get(at).filter(|_| at < end) {
            let skipped = open.iter().find_map(|open| match *open {
                Open::Clip(clip) => (clip == at).then_some(at),
                Open::Skipped { from, to } => (from..=to).contains(&at).then_some(to),
            });
            if let Some(last) = skipped {
                self.push_faded(cmd, &mut faded)?;
                at = last + 1;
                continue;
            }
            let run = list.glyph_run_at(at).map(|run| run.commands());
            let run = run.filter(|run| run.end <= end);
            let next = run.as_ref().map_or(at + 1, |run| run.end);
            let square = squared(list, commands, &open, cmd);
            match cmd {
                PaintCmd::BeginSubtree { .. }
                | PaintCmd::EndSubtree
                | PaintCmd::BackgroundBlur { .. }
                | PaintCmd::Glass { .. } => {}
                _ if square.is_some() => self.close_cut()?,
                _ => self.open_cut()?,
            }
            let is_blurred = pushed.last().is_some_and(|(_, is_blurred)| *is_blurred);
            let start = self.builder.commands.len();
            match cmd {
                PaintCmd::BeginSubtree { .. }
                | PaintCmd::EndSubtree
                | PaintCmd::BackgroundBlur { .. }
                | PaintCmd::Glass { .. } => {}
                PaintCmd::PushIsolatedLayer {
                    layer_blur_radius, ..
                } => {
                    let blurs = layer_blur_radius.is_some_and(|radius| radius > 0.0)
                        || list.texture_layer(at).is_some();
                    pushed.push((start, is_blurred || blurs));
                    self.push(cmd)?;
                    if let Some(prog) = list.progressive_layer_blur(at) {
                        self.builder.mark_progressive_layer_blur(start, prog)?;
                    }
                    if let Some(tex) = list.texture_layer(at) {
                        self.builder.mark_texture_layer(start, tex)?;
                    }
                }
                PaintCmd::PushPassThroughLayer { .. } => {
                    pushed.push((start, is_blurred));
                    self.push(cmd)?;
                }
                PaintCmd::PushClip { .. } | PaintCmd::PushMaskGroup { .. } => {
                    pushed.push((start, is_blurred));
                    self.push(cmd)?;
                }
                PaintCmd::BeginMaskContent => self.push(cmd)?,
                PaintCmd::PopClip
                | PaintCmd::PopIsolatedLayer
                | PaintCmd::PopPassThroughLayer
                | PaintCmd::PopMaskGroup => {
                    let (from, _) = pushed.pop().ok_or_else(unbalanced)?;
                    let last = self.builder.commands.last();
                    let is_empty =
                        from + 1 == start || matches!(last, Some(PaintCmd::BeginMaskContent));
                    if is_empty {
                        self.builder.truncate_commands(from);
                    } else {
                        self.push(cmd)?;
                    }
                }
                _ => {
                    if is_blurred || commands[at..next].iter().any(&mut *touches) {
                        for cmd in &commands[at..next] {
                            let square = square.map(|square| self.endless.unwrap_or(square));
                            match square {
                                Some(square) => self.push_square(cmd, square)?,
                                None => self.push(cmd)?,
                            }
                            if run.is_some() {
                                self.builder.mark_glyph(start)?;
                            }
                        }
                    }
                }
            }
            at = next;
        }
        if !pushed.is_empty() {
            return Err(unbalanced());
        }
        self.close_cut()?;
        for start in faded.into_iter().rev() {
            if start + 1 == self.builder.commands.len() {
                self.builder.truncate_commands(start);
            } else {
                self.builder.push_cmd(PaintCmd::PopPassThroughLayer)?;
            }
        }
        Ok(())
    }

    fn open_cut(&mut self) -> DesignResult<()> {
        let Some(cut) = self.cut.filter(|_| !self.is_cut_open) else {
            return Ok(());
        };
        let path = self.builder.push_path(PathData::rect(cut))?;
        self.builder.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            inverted: false,
        })?;
        self.is_cut_open = true;
        Ok(())
    }

    fn close_cut(&mut self) -> DesignResult<()> {
        if std::mem::take(&mut self.is_cut_open) {
            self.builder.push_cmd(PaintCmd::PopClip)?;
        }
        Ok(())
    }

    /// Opens a layer with the opacity of `cmd`, if that opens a plain one that fades.
    fn push_faded(&mut self, cmd: &PaintCmd, faded: &mut Vec<usize>) -> DesignResult<()> {
        let (PaintCmd::PushPassThroughLayer { opacity, .. }
        | PaintCmd::PushIsolatedLayer {
            opacity,
            blend_mode: BlendMode::Normal,
            ..
        }) = cmd
        else {
            return Ok(());
        };
        if *opacity < 1.0 {
            self.close_cut()?;
            faded.push(self.builder.commands.len());
            self.builder.push_cmd(PaintCmd::PushPassThroughLayer {
                opacity: *opacity,
                roi_scene_bounds: None,
            })?;
        }
        Ok(())
    }

    /// Copies a fill with `square` for its path.
    fn push_square(&mut self, cmd: &PaintCmd, square: [f32; 4]) -> DesignResult<()> {
        let mut new = cmd.clone();
        if let PaintCmd::FillPath {
            path,
            paint,
            transform,
            ..
        } = &mut new
        {
            if self.endless.is_some() {
                *transform = Transform2D::identity();
            }
            *path = self.builder.push_path(PathData::rect(square))?;
            self.paint(paint)?;
        }
        self.builder.push_cmd(new).map(|_| ())
    }

    fn push(&mut self, cmd: &PaintCmd) -> DesignResult<()> {
        let mut new = cmd.clone();
        match &mut new {
            PaintCmd::FillPath { path, paint, .. } | PaintCmd::StrokePath { path, paint, .. } => {
                *path = self.path(*path)?;
                self.paint(paint)?;
            }
            PaintCmd::PushClip { path, .. } => *path = self.path(*path)?,
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs.clear(),
            PaintCmd::PushMaskGroup {
                vector_mask: Some((path, ..)),
                ..
            } => *path = self.path(*path)?,
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                match source {
                    EffectSource::Path { path, .. } | EffectSource::RoundRect { path, .. } => {
                        *path = self.path(*path)?;
                    }
                    EffectSource::SpreadPath {
                        path, spread_path, ..
                    } => {
                        *path = self.path(*path)?;
                        *spread_path = self.path(*spread_path)?;
                    }
                    EffectSource::Boolean(id) => *id = self.boolean(*id)?,
                    EffectSource::SpreadBoolean { own, cast } => {
                        *own = self.boolean(*own)?;
                        *cast = self.boolean(*cast)?;
                    }
                }
            }
            PaintCmd::FillBoolean { bool_id, paint, .. }
            | PaintCmd::StrokeBoolean { bool_id, paint, .. } => {
                *bool_id = self.boolean(*bool_id)?;
                self.paint(paint)?;
            }
            _ => {}
        }
        self.builder.push_cmd(new).map(|_| ())
    }

    fn path(&mut self, id: PathId) -> DesignResult<PathId> {
        if let Some(known) = self.paths.get(&id.0) {
            return Ok(*known);
        }
        let path =
            self.list.path(id).cloned().ok_or_else(|| {
                DesignError::Internal(format!("display list has no path {}", id.0))
            })?;
        let new = self
            .builder
            .push_rounded_path(path, self.list.rounded_rect(id))?;
        self.paths.insert(id.0, new);
        if let Some(mut fill) = self.list.fading_fill(id).cloned() {
            for (paint, _) in &mut fill.paints {
                self.paint(paint)?;
            }
            self.builder.set_fading_fill(new, fill)?;
        }
        Ok(new)
    }

    fn boolean(&mut self, id: BooleanId) -> DesignResult<BooleanId> {
        if let Some(known) = self.booleans.get(&id.0) {
            return Ok(*known);
        }
        let mut expr = self.list.boolean(id).cloned().ok_or_else(|| {
            DesignError::Internal(format!("display list has no boolean expression {}", id.0))
        })?;
        let mut left = vec![&mut expr];
        while let Some(expr) = left.pop() {
            match expr {
                BooleanExpr::Leaf { path, .. } => *path = self.path(*path)?,
                BooleanExpr::Combine { children, .. } => left.extend(children),
            }
        }
        let new = match self.list.boolean_anchor(id) {
            Some(anchor) => self.builder.push_boolean_at(expr, anchor)?,
            None => self.builder.push_boolean(expr)?,
        };
        self.booleans.insert(id.0, new);
        Ok(new)
    }

    fn paint(&mut self, paint: &mut ResolvedPaint) -> DesignResult<()> {
        if let ResolvedPaint::LinearGradient { stops, .. }
        | ResolvedPaint::RadialGradient { stops, .. }
        | ResolvedPaint::AngularGradient { stops, .. }
        | ResolvedPaint::DiamondGradient { stops, .. } = paint
        {
            *stops = self.builder.push_stops(self.list.stops(*stops).to_vec())?;
        }
        Ok(())
    }
}

/// Fills `area` with one colour.
fn push_ground(
    builder: &mut DisplayListBuilder,
    area: [f32; 4],
    color: ColorRgba,
) -> DesignResult<()> {
    let path = builder.push_path(PathData::rect(area))?;
    builder.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [area[2] - area[0], area[3] - area[1]],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })?;
    Ok(())
}

fn unbalanced() -> DesignError {
    DesignError::Internal("unbalanced display list behind a background blur".to_owned())
}

/// The pushes that `commands` leave open.
fn open_at_end(commands: &[PaintCmd]) -> Vec<Open> {
    let mut open = Vec::new();
    for (at, cmd) in commands.iter().enumerate() {
        match cmd {
            PaintCmd::PushClip { .. } => open.push(Open::Clip(at)),
            PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. } => open.push(Open::Skipped { from: at, to: at }),
            // What is left of the mask is its content.
            PaintCmd::BeginMaskContent => {
                if let Some(Open::Skipped { to, .. }) = open.last_mut() {
                    *to = at;
                }
            }
            PaintCmd::PopClip
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PopMaskGroup => {
                open.pop();
            }
            _ => {}
        }
    }
    open
}

/// The box to draw instead of the path of `cmd`, if that is the fill of a frame whose round clip is still open.
fn squared(
    list: &DisplayList,
    commands: &[PaintCmd],
    open: &[Open],
    cmd: &PaintCmd,
) -> Option<[f32; 4]> {
    let PaintCmd::FillPath {
        path, transform, ..
    } = cmd
    else {
        return None;
    };
    let filled = list.path(*path)?.bounds;
    open.iter().find_map(|open| {
        let Open::Clip(at) = *open else {
            return None;
        };
        let PaintCmd::PushClip {
            path: clip,
            transform: of_clip,
            inverted: false,
            ..
        } = commands.get(at)?
        else {
            return None;
        };
        // An opaque inside stroke lets the fill end within the outline.
        let is_inset = || {
            let outline = list.rounded_rect(*clip)?;
            list.rounded_rect(*path)?;
            let mut gaps = filled.iter().zip(outline.rect).map(|(a, b)| (a - b).abs());
            gaps.all(|gap| gap <= FILL_INSET).then_some(())
        };
        let is_own = transform == of_clip && (clip == path || is_inset().is_some());
        is_own.then_some(filled)
    })
}

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
