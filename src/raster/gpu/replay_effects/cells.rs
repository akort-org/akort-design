use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::flatten::FlattenedPath;
use super::super::replay::{boolean_expr, path_data};
use super::super::replay_state::GpuReplaySession;
use super::composite::composite_image;
use super::passes::Region;
use crate::error::DesignResult;
use crate::ir::{BlendMode, BooleanOp, CapabilityDiagnostic};
use crate::raster::display_list::{BooleanExpr, DisplayList, EffectSource};
use crate::raster::push_diagnostic_dedup_into;

/// Most shapes of a Boolean, and so most clips at a time, that an inner shadow is clipped by per sample.
pub(super) const MAX_SAMPLE_LEAVES: usize = 8;
/// Most disjoint cells of a Boolean, each of which composites the shadow once.
pub(super) const MAX_SAMPLE_CELLS: usize = 4;

/// One outline that a sample has to lie in, or outside of when `inverted`.
#[derive(Debug, Clone)]
pub(super) struct SampleClip {
    outline: Arc<FlattenedPath>,
    inverted: bool,
}

/// Samples that pass every clip; without a clip these are all samples.
pub(super) type SampleCell = Vec<SampleClip>;

/// Disjoint cells that make up the inside and the outside of a shape; `None` for more than [`MAX_SAMPLE_CELLS`].
#[derive(Debug)]
struct ShapeCells {
    inside: Option<Vec<SampleCell>>,
    outside: Option<Vec<SampleCell>>,
}

impl ShapeCells {
    fn of(outline: FlattenedPath) -> Self {
        if outline.is_empty() {
            return Self {
                inside: Some(Vec::new()),
                outside: Some(vec![Vec::new()]),
            };
        }
        let outline = Arc::new(outline);
        let cell = |inverted| {
            let outline = Arc::clone(&outline);
            Some(vec![vec![SampleClip { outline, inverted }]])
        };
        Self {
            inside: cell(false),
            outside: cell(true),
        }
    }

    fn combine(self, op: BooleanOp, next: &Self) -> Self {
        let (inside, outside) = (&self.inside, &self.outside);
        let (inside, outside) = match op {
            BooleanOp::Union => (
                either(self.inside.clone(), both(outside, &next.inside)),
                both(outside, &next.outside),
            ),
            BooleanOp::Intersect => (
                both(inside, &next.inside),
                either(self.outside.clone(), both(inside, &next.outside)),
            ),
            BooleanOp::Subtract => (
                both(inside, &next.outside),
                either(self.outside.clone(), both(inside, &next.inside)),
            ),
            BooleanOp::Exclude => (
                either(both(inside, &next.outside), both(outside, &next.inside)),
                either(both(inside, &next.inside), both(outside, &next.outside)),
            ),
        };
        Self { inside, outside }
    }
}

/// Cells of two disjoint sets of samples together.
fn either(a: Option<Vec<SampleCell>>, b: Option<Vec<SampleCell>>) -> Option<Vec<SampleCell>> {
    let mut cells = a?;
    cells.extend(b?);
    (cells.len() <= MAX_SAMPLE_CELLS).then_some(cells)
}

/// Cells of the samples that two sets share.
fn both(a: &Option<Vec<SampleCell>>, b: &Option<Vec<SampleCell>>) -> Option<Vec<SampleCell>> {
    let (a, b) = (a.as_ref()?, b.as_ref()?);
    if a.len() * b.len() > MAX_SAMPLE_CELLS {
        return None;
    }
    let pairs = a.iter().flat_map(|a| b.iter().map(move |b| (a, b)));
    Some(pairs.map(|(a, b)| [&a[..], &b[..]].concat()).collect())
}

/// Disjoint cells that together cover `own` in the current frame; `None`, which is reported, for a Boolean over the caps.
pub(super) fn sample_cells(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    own: &EffectSource,
) -> DesignResult<Option<Vec<SampleCell>>> {
    let id = match *own {
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        }
        | EffectSource::RoundRect {
            path,
            fill_rule,
            transform,
            ..
        }
        | EffectSource::SpreadPath {
            path,
            fill_rule,
            transform,
            ..
        } => {
            let canvas_ts = session.canvas_ts(transform)?;
            let flat = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
            return Ok(ShapeCells::of(flat).inside);
        }
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => id,
    };
    let expr = boolean_expr(dl, id)?;
    let leaves = leaf_count(expr);
    if leaves <= MAX_SAMPLE_LEAVES {
        // Without any path there is no sample to shade.
        let Some(shape) = boolean_cells(session, dl, expr)? else {
            return Ok(Some(Vec::new()));
        };
        if shape.inside.is_some() {
            return Ok(shape.inside);
        }
    }
    let diagnostic = CapabilityDiagnostic {
        code: "InnerShadowSampleClipFallback".to_owned(),
        node_id: None,
        message: format!(
            "inner shadow of a Boolean of {leaves} shapes needs more than {MAX_SAMPLE_LEAVES} clips or {MAX_SAMPLE_CELLS} disjoint parts; it is scaled by pixel coverage instead, so the content may show through at its edges"
        ),
    };
    push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    Ok(None)
}

fn leaf_count(expr: &BooleanExpr) -> usize {
    match expr {
        BooleanExpr::Leaf { .. } => 1,
        BooleanExpr::Combine { children, .. } => children.iter().map(leaf_count).sum(),
    }
}

/// Folds like the Boolean's coverage mask, which also skips operands without a path; `None` when all are.
fn boolean_cells(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
) -> DesignResult<Option<ShapeCells>> {
    let (op, children) = match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => {
            let path = path_data(dl, *path)?;
            if path.to_tiny_skia_path().is_none() {
                return Ok(None);
            }
            let canvas_ts = session.canvas_ts(*transform)?;
            let flat = session.flatten(path, *fill_rule, &canvas_ts)?;
            return Ok(Some(ShapeCells::of(flat)));
        }
        BooleanExpr::Combine { op, children } => (*op, children),
    };
    let mut total: Option<ShapeCells> = None;
    for child in children {
        let Some(next) = boolean_cells(session, dl, child)? else {
            continue;
        };
        total = Some(match total {
            None => next,
            Some(total) => total.combine(op, &next),
        });
    }
    Ok(total)
}

/// Composites the `image` of `region` once into every sample of the disjoint `cells`, under the active clips.
pub(super) fn composite_inside(
    session: &mut GpuReplaySession<'_>,
    image: &PooledTexture,
    region: Region,
    blend_mode: BlendMode,
    cells: &[SampleCell],
) -> DesignResult<()> {
    for cell in cells {
        for clip in cell {
            session.push_clip(Arc::clone(&clip.outline), clip.inverted)?;
        }
        composite_image(session, image, region.origin(), 1.0, blend_mode)?;
        for _ in cell {
            session.pop_clip()?;
        }
    }
    Ok(())
}
