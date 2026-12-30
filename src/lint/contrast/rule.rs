//! The `wcag-contrast` rule: judges every text against what is painted below and above it.

use std::cell::OnceCell;
use std::fmt::Write as _;

use crate::ir::{
    AkDesignDocument, ColorRgba, ExpandedInstance, LintIssue, LintSeverity, NodeKind, OccurrenceId,
    ProjectSourceIndex, ResolvedView, TextData, TextStyle,
};
use crate::layout::resolve_occurrence;
use crate::lint::rules::{RULE_WCAG_CONTRAST, has_uncovered_text, make_issue, run_covers_text};
use crate::raster::display_list::record_text::ink_bounds::text_ink_bounds;

use super::compose::{Cause, Group, Item, Outcome, collect_cuts, compose};
use super::ink::InkArea;
use super::look::{SLIVER, ink_item};
use super::scene::{Scene, composited, masked};
use super::shape::{Edges, Shape, intersect, is_disjoint, is_upright, world_edges};
use super::{
    OPAQUE_WHITE, collect_ancestors_and_backdrop, contrast_ratio, has_unknown_backdrop,
    has_visible_ancestor_chain, is_large_text, required_contrast_ratio, resolve_run_foreground,
    resolve_text_foreground, unknown_text_paint,
};

/// Rectangles into which the layers may cut the area of one text.
const MAX_CELLS: usize = 1024;
/// Only an instance of the component knows what lies below; it is judged there.
const UNPLACED: &str = "component without a backdrop";

/// The `wcag-contrast` checks of one view.
///
/// A text visits the siblings at each ancestor that touch its letters. The first text pays for one pass over all layers.
pub(crate) struct ContrastRule<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    scene: OnceCell<Scene<'a>>,
}

/// One rectangle of the text with a single colour below every point of it, or the colours it may have.
struct Cell {
    edges: Edges,
    outcomes: Vec<Outcome>,
}

/// The colours over the area of a text.
struct Ground {
    cells: Vec<Cell>,
    /// Where letters are sure to stand.
    sure: Option<Edges>,
}

/// One colour of a text, with what it takes to pass.
struct Part {
    label: Option<(usize, usize, usize)>,
    color: ColorRgba,
    font_size: f32,
    weight: u16,
}

struct Failure {
    ratio: f64,
    fg: ColorRgba,
    bg: ColorRgba,
    /// The layer that hides the text, and whether it hides all of it.
    hidden_by: Option<(usize, bool)>,
}

enum Verdict {
    Pass,
    Fail(Failure),
    Unknown(Cause),
}

impl Ground {
    fn judge(&self, ink: usize, threshold: f64, is_whole: bool) -> Verdict {
        let ratio = |outcome: &Outcome| contrast_ratio(outcome.fg[ink], outcome.bg);
        let fails = |outcome: &Outcome| outcome.unknown.is_none() && ratio(outcome) < threshold;
        let is_sure = |cell: &Cell| {
            let [left, top, right, bottom] = intersect(self.sure.unwrap_or_default(), cell.edges);
            is_whole
                && cell.outcomes.len() == 1
                && right - left >= SLIVER.min(cell.edges[2] - cell.edges[0])
                && bottom - top >= SLIVER.min(cell.edges[3] - cell.edges[1])
        };
        let all = || self.cells.iter().flat_map(|cell| &cell.outcomes);
        let all_fail = all().all(fails);
        let worst = self
            .cells
            .iter()
            .filter(|cell| all_fail || is_sure(cell))
            .flat_map(|cell| &cell.outcomes)
            .filter(|outcome| fails(outcome))
            .min_by(|a, b| ratio(a).total_cmp(&ratio(b)));
        if let Some(worst) = worst {
            let is_all = all().all(|outcome| outcome.hidden_by.is_some());
            return Verdict::Fail(Failure {
                ratio: ratio(worst),
                fg: worst.fg[ink],
                bg: worst.bg,
                hidden_by: worst.hidden_by.map(|layer| (layer, is_all)),
            });
        }
        if let Some(cause) = all().find_map(|outcome| outcome.unknown) {
            return Verdict::Unknown(cause);
        }
        all()
            .find(|outcome| fails(outcome))
            .map_or(Verdict::Pass, |outcome| {
                Verdict::Unknown(Cause {
                    reason: "it passes on some of the colors around it and fails on others",
                    layer: outcome.left_open_by.or(outcome.hidden_by).or(outcome.top),
                })
            })
    }
}

impl<'a> ContrastRule<'a> {
    pub(crate) fn new(doc: &'a AkDesignDocument, resolved: &'a ResolvedView) -> Self {
        Self {
            doc,
            resolved,
            scene: OnceCell::new(),
        }
    }

    fn scene(&self) -> &Scene<'a> {
        self.scene
            .get_or_init(|| Scene::new(self.doc, self.resolved))
    }

    pub(crate) fn check(
        &self,
        occ_id: &OccurrenceId,
        inst: &ExpandedInstance,
        source_index: Option<&ProjectSourceIndex>,
        issues: &mut Vec<LintIssue>,
    ) {
        let node = &inst.effective_node;
        let Some(text) = &node.text else { return };
        if node.opacity <= 0.0
            || text.content.trim().is_empty()
            || !has_visible_ancestor_chain(occ_id, self.doc, self.resolved)
        {
            return;
        }
        let mut report = |severity, message, hint| {
            let source = Some(&inst.source_node_id);
            issues.push(make_issue(
                RULE_WCAG_CONTRAST,
                severity,
                source,
                self.doc,
                source_index,
                message,
                hint,
            ));
        };
        let undetermined = |reason: &str| {
            format!(
                "Text node `{}` contrast not determined: {reason}",
                node.name
            )
        };
        if let Some(reason) = unknown_text_paint(occ_id, node, self.resolved) {
            let message = undetermined(&format!("the text itself is painted with {reason}"));
            report(LintSeverity::Info, message, None);
        }
        let parts = self.parts(occ_id, inst, text);
        if parts.is_empty() {
            return;
        }
        let colors: Vec<ColorRgba> = parts.iter().map(|part| part.color).collect();
        let ground = match self.ground(occ_id, inst, &colors) {
            Ok(Some(ground)) => ground,
            // Clipped away or masked out entirely.
            Ok(None) => return,
            Err(cause) => {
                report(LintSeverity::Info, undetermined(&self.explain(cause)), None);
                return;
            }
        };

        let is_whole = parts.len() == 1;
        let mut causes: Vec<Cause> = Vec::new();
        for (ink, part) in parts.iter().enumerate() {
            let threshold = required_contrast_ratio(part.font_size, part.weight);
            match ground.judge(ink, threshold, is_whole) {
                Verdict::Pass => {}
                Verdict::Fail(failure) => {
                    let (message, hint) = self.failure(&node.name, part, &failure);
                    report(LintSeverity::Error, message, Some(hint));
                }
                Verdict::Unknown(cause) if cause.reason == UNPLACED => {}
                Verdict::Unknown(cause) if causes.contains(&cause) => {}
                Verdict::Unknown(cause) => {
                    causes.push(cause);
                    report(LintSeverity::Info, undetermined(&self.explain(cause)), None);
                }
            }
        }
    }

    fn explain(&self, cause: Cause) -> String {
        cause.layer.map_or_else(
            || cause.reason.to_owned(),
            |layer| format!("{}, layer `{}`", cause.reason, self.scene().name(layer)),
        )
    }

    fn failure(&self, name: &str, part: &Part, failure: &Failure) -> (String, String) {
        let threshold = required_contrast_ratio(part.font_size, part.weight);
        let size = if is_large_text(part.font_size, part.weight) {
            "large"
        } else {
            "normal"
        };
        let (mut message, mut target) = (format!("Text node `{name}`"), "color".to_owned());
        if let Some((run, start, end)) = part.label {
            let _ = write!(message, " span[{run}] ({start}..{end})");
            target = format!("color of span[{run}]");
        }
        let _ = write!(
            message,
            " contrast ratio {:.2}:1 is below WCAG AA {threshold:.1}:1 ({size} text, fg {}, bg {})",
            failure.ratio,
            failure.fg.to_hex_string(),
            failure.bg.to_hex_string()
        );
        let Some((layer, is_all)) = failure.hidden_by else {
            let hint = format!(
                "Adjust foreground or background {target} to achieve at least {threshold:.1}:1 contrast"
            );
            return (message, hint);
        };
        let cover = self.scene().name(layer);
        let extent = if is_all {
            "covers it"
        } else {
            "covers part of it"
        };
        let _ = write!(message, ": layer `{cover}` {extent}");
        (
            message,
            format!("Move the text above `{cover}`, or move `{cover}` away from it"),
        )
    }

    /// The colours of a text: that of the node where a letter shows it, and that of each run.
    fn parts(&self, occ_id: &OccurrenceId, inst: &ExpandedInstance, text: &TextData) -> Vec<Part> {
        let node = &inst.effective_node;
        let part = |label: Option<(usize, usize, usize)>, color, style: &TextStyle| {
            let default = &text.default_style;
            let is_sized = label.is_none() || style.font_size > 0.0;
            let has_weight = label.is_none() || style.font.weight > 0;
            Part {
                label,
                color,
                font_size: if is_sized { style } else { default }.font_size,
                weight: if has_weight { style } else { default }.font.weight,
            }
        };
        let own = has_uncovered_text(&text.content, &text.runs, true)
            .then(|| resolve_text_foreground(occ_id, node, self.resolved))
            .flatten()
            .map(|color| part(None, color, &text.default_style));
        let runs = text.runs.iter().enumerate();
        let runs = runs
            .filter(|(_, run)| run_covers_text(&text.content, run, true))
            .filter_map(|(at, run)| {
                let color = resolve_run_foreground(occ_id, node, at, run, self.resolved)?;
                Some(part(Some((at, run.start, run.end)), color, &run.style))
            });
        own.into_iter().chain(runs).collect()
    }

    /// The area of the letters on the page.
    fn ink(&self, occ_id: &OccurrenceId, inst: &ExpandedInstance, at: usize) -> Option<InkArea> {
        let source = &inst.source_node_id;
        let occ = resolve_occurrence(self.doc, self.resolved, occ_id, source)?;
        let place = self.scene().place(at);
        let [w, h] = place.size;
        let stored = text_ink_bounds(self.doc, self.resolved, &occ, w, h)
            .map(|ink| [ink.left(), ink.top(), ink.right(), ink.bottom()]);
        occ.node
            .text
            .as_ref()
            .map(|text| InkArea::of(text, place.size, stored))
    }

    /// What the text is painted on; `None` if no letter shows.
    fn ground(
        &self,
        occ_id: &OccurrenceId,
        inst: &ExpandedInstance,
        colors: &[ColorRgba],
    ) -> Result<Option<Ground>, Cause> {
        let scene = self.scene();
        let lost = |reason| Cause {
            reason,
            layer: None,
        };
        let at = scene
            .find(occ_id)
            .ok_or_else(|| lost("the text is not part of the view"))?;
        let ink = self
            .ink(occ_id, inst, at)
            .ok_or_else(|| lost("the text has no content"))?;
        let place = scene.place(at);
        let mut area = world_edges(place.world, ink.outer);
        let mut sure = is_upright(place.world).then(|| world_edges(place.world, ink.sure));
        if inst.effective_node.kind == NodeKind::TextPath {
            area = world_edges(place.world, [0.0, 0.0, place.size[0], place.size[1]]);
            sure = None;
        }

        let chain: Vec<usize> = std::iter::successors(Some(at), |&at| scene.parent(at)).collect();
        // Without layout nothing says which siblings touch the text, so only its ancestors count.
        if place.has_box {
            for &layer in &chain {
                let clip = (layer != at)
                    .then(|| scene.look(layer).clip.as_ref())
                    .flatten();
                let mask = scene.mask_over(layer).map(|mask| scene.look(mask));
                let mask = mask.and_then(|look| look.mask.as_ref());
                for edges in clip.into_iter().chain(mask).filter_map(Shape::bounds) {
                    area = intersect(area, edges);
                    sure = sure.map(|sure| intersect(sure, edges));
                }
            }
            if is_disjoint(area, area) {
                return Ok(None);
            }
        }

        let look = scene.look(at);
        let mut items = vec![ink_item(colors)];
        if let Some(reason) = look.spoiled {
            items = vec![Item::Group(Group {
                layer: at,
                opacity: 1.0,
                spoiled: Some(reason),
                cover: Shape::Everywhere,
                items,
            })];
        }
        for &layer in &chain {
            if layer != at {
                let look = scene.look(layer);
                // The text shows only where the clip is open, and `area` is cut to it.
                items = if place.has_box {
                    composited(layer, look, items, None)
                } else {
                    composited(layer, &look.filling_everything(), items, None)
                };
            }
            if !place.has_box {
                continue;
            }
            if let Some(mask) = scene.mask_over(layer) {
                let mut look = scene.look(mask).clone();
                look.mask = look.mask.map(|_| Shape::Everywhere);
                items = vec![masked(items, mask, &look)];
            }
            let [mut below, above] = scene.around(layer, area);
            below.append(&mut items);
            below.extend(above);
            items = below;
        }

        let (_, page) = collect_ancestors_and_backdrop(occ_id, self.doc, self.resolved);
        let is_unplaced = has_unknown_backdrop(occ_id, self.doc, self.resolved);
        let unknown = is_unplaced.then(|| lost(UNPLACED));
        let base = Outcome::base(page.unwrap_or(OPAQUE_WHITE), unknown);
        let cells = cells(&items, area)
            .ok_or_else(|| lost("too many layers touch the text"))?
            .into_iter()
            .map(|edges| Cell {
                edges,
                outcomes: compose(&items, edges, vec![base.clone()]),
            })
            .collect();
        Ok(Some(Ground { cells, sure }))
    }
}

/// Cuts `area` along the sides of the layers; `None` for too many of them.
fn cells(items: &[Item], area: Edges) -> Option<Vec<Edges>> {
    let (mut xs, mut ys) = (vec![area[0], area[2]], vec![area[1], area[3]]);
    collect_cuts(items, area, &mut xs, &mut ys);
    for sides in [&mut xs, &mut ys] {
        sides.sort_by(f32::total_cmp);
        sides.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    }
    if (xs.len() - 1) * (ys.len() - 1) > MAX_CELLS {
        return None;
    }
    let mut cells: Vec<Edges> = Vec::new();
    for y in ys.windows(2) {
        cells.extend(xs.windows(2).map(|x| [x[0], y[0], x[1], y[1]]));
    }
    let is_wide = |cell: &Edges| cell[2] - cell[0] >= SLIVER && cell[3] - cell[1] >= SLIVER;
    if cells.iter().any(is_wide) {
        cells.retain(is_wide);
    } else if cells.is_empty() {
        cells.push(area);
    }
    Some(cells)
}
