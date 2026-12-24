//! What Figma draws once more behind a glass: the commands below it that touch its box, without any background blur.

use std::collections::BTreeMap;

use super::{
    BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathData,
    PathFillRule, PathId, ResolvedPaint,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;

/// Farthest that the fill of a frame lies within its outline, under an opaque inside stroke.
const FILL_INSET: f32 = 0.51;

impl DisplayList {
    /// The canvas below the command `end` in `area` of the scene, as a list of its own over `page`; `touches` says whether a command of a list may draw there.
    ///
    /// Layers that are still open count as plain ones, and their clips are left to the caller: Figma does not cut what it blurs to round corners, so the fill of such a frame has square ones here. Background blurs are left out, because Figma sees the fill of a lower glass but not its blur.
    pub(in crate::raster) fn backdrop(
        &self,
        end: usize,
        area: [f32; 4],
        page: ColorRgba,
        budget: &RequestMemoryBudget,
        mut touches: impl FnMut(&Self, &PaintCmd) -> bool,
    ) -> DesignResult<Self> {
        let mut builder = DisplayListBuilder::new(self.crop_bounds, None, budget.clone())?;
        let path = builder.push_path(PathData::rect(area))?;
        builder.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [area[2] - area[0], area[3] - area[1]],
            paint: ResolvedPaint::Solid(ColorRgba { a: 1.0, ..page }),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })?;
        if let Some(underlay) = self.underlay.as_deref() {
            Copier::new(underlay, &mut builder)
                .copy(underlay.commands.len(), &mut |cmd| touches(underlay, cmd))?;
        }
        Copier::new(self, &mut builder).copy(end, &mut |cmd| touches(self, cmd))?;
        Ok(builder.finish())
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
}

impl<'l, 'b> Copier<'l, 'b> {
    fn new(list: &'l DisplayList, builder: &'b mut DisplayListBuilder) -> Self {
        Self {
            list,
            builder,
            paths: BTreeMap::new(),
            booleans: BTreeMap::new(),
        }
    }

    fn copy(mut self, end: usize, touches: &mut impl FnMut(&PaintCmd) -> bool) -> DesignResult<()> {
        let list = self.list;
        let commands = list.commands.get(..end).ok_or_else(|| {
            DesignError::Internal(format!("a backdrop ends beyond its list, at {end}"))
        })?;
        let open = open_at_end(commands);
        // Places of the pushes in the new list, and whether what lies in them is blurred together.
        let mut pushed: Vec<(usize, bool)> = Vec::new();
        let mut at = 0;
        while let Some(cmd) = commands.get(at) {
            let skipped = open.iter().find_map(|open| match *open {
                Open::Clip(clip) => (clip == at).then_some(at),
                Open::Skipped { from, to } => (from..=to).contains(&at).then_some(to),
            });
            if let Some(last) = skipped {
                at = last + 1;
                continue;
            }
            let run = list.glyph_run_at(at).map(|run| run.commands());
            let run = run.filter(|run| run.end <= end);
            let next = run.as_ref().map_or(at + 1, |run| run.end);
            let is_blurred = pushed.last().is_some_and(|(_, is_blurred)| *is_blurred);
            let start = self.builder.commands.len();
            match cmd {
                PaintCmd::BeginSubtree { .. }
                | PaintCmd::EndSubtree
                | PaintCmd::BackgroundBlur { .. } => {}
                PaintCmd::PushIsolatedLayer {
                    layer_blur_radius, ..
                }
                | PaintCmd::PushPassThroughLayer {
                    layer_blur_radius, ..
                } => {
                    let blurs = layer_blur_radius.is_some_and(|radius| radius > 0.0);
                    pushed.push((start, is_blurred || blurs));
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
                            match squared(list, commands, &open, cmd) {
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
        if pushed.is_empty() {
            Ok(())
        } else {
            Err(unbalanced())
        }
    }

    /// Copies a fill with `square` for its path.
    fn push_square(&mut self, cmd: &PaintCmd, square: [f32; 4]) -> DesignResult<()> {
        let mut new = cmd.clone();
        if let PaintCmd::FillPath { path, paint, .. } = &mut new {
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
        let new = self.builder.push_boolean(expr)?;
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
