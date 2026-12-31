//! The `wcag-contrast` rule: judges every text against what is painted below and above it.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::ir::{
    AkDesignDocument, ColorRgba, ExpandedInstance, LintIssue, LintSeverity, NodeId, NodeKind,
    NodeRecord, OccurrenceId, ProjectSourceIndex, ResolvedView, TextData, TextStyle,
};
use crate::layout::resolve_occurrence;
use crate::lint::LintScope;
use crate::lint::rules::{RULE_WCAG_CONTRAST, has_uncovered_text, make_issue, run_covers_text};
use crate::raster::display_list::record_text::ink_bounds::text_ink_bounds;

use super::area::Area;
use super::compose::{Cause, Group, Item, Outcome, collect_above, collect_cuts, compose, without};
use super::ink::InkArea;
use super::look::{SLIVER, ink_item};
use super::scene::{Scene, composited, masked};
use super::shape::{Edges, Shape, intersect, is_upright, world_edges};
use super::{
    OPAQUE_WHITE, collect_ancestors_and_backdrop, contrast_ratio, drawn_node, drawn_opacity,
    is_large_text, is_unknown_backdrop, parent_step, required_contrast_ratio,
    resolve_run_foreground, resolve_text_foreground, unknown_text_paint,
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
    /// Memo of "occurrence and all ancestors drawn": O(N) over N texts instead of O(N^2) ancestor clones.
    drawn_ancestry: RefCell<HashMap<OccurrenceId, bool>>,
    /// Memo of `(page_backdrop, is_unknown_backdrop)` by parent: O(1) per sibling text instead of O(N).
    backdrop_by_parent: RefCell<HashMap<OccurrenceId, (Option<ColorRgba>, bool)>>,
}

/// One part of the text with a single colour below every point of it, or the colours it may have.
struct Cell {
    area: Area,
    outcomes: Vec<Outcome>,
}

/// The colours over the area of a text.
struct Ground {
    cells: Vec<Cell>,
    /// Where letters are sure to stand.
    sure: Option<Edges>,
    /// A mask over the text whose outline is not known, so that the text may not show.
    vague_mask: Option<usize>,
    items: Vec<Item>,
    base: Outcome,
    /// The text and the layers around it.
    chain: Vec<usize>,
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
    /// The translucent layer above the text without which it would pass.
    dimmed_by: Option<usize>,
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
            let edges = cell.area.bounds();
            let [left, top, right, bottom] = intersect(self.sure.unwrap_or_default(), edges);
            is_whole
                && cell.outcomes.len() == 1
                && right - left >= SLIVER.min(edges[2] - edges[0])
                && bottom - top >= SLIVER.min(edges[3] - edges[1])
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
        if let Some(layer) = self.vague_mask.filter(|_| worst.is_some()) {
            return Verdict::Unknown(Cause {
                reason: "mask",
                layer: Some(layer),
            });
        }
        if let Some(worst) = worst {
            let is_all = all().all(|outcome| outcome.hidden_by.is_some());
            return Verdict::Fail(Failure {
                ratio: ratio(worst),
                fg: worst.fg[ink],
                bg: worst.bg,
                hidden_by: worst.hidden_by.map(|layer| (layer, is_all)),
                dimmed_by: None,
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

    /// The layer above the text that turns a pass into a failure; `None` if the text fails without any of them.
    fn dimming_layer(&self, ink: usize, threshold: f64, is_whole: bool) -> Option<usize> {
        let mut above = None;
        collect_above(&self.items, &self.chain, &mut above);
        let above = above?;
        let judge = |shown: usize| {
            let items = without(&self.items, &above[shown..], &mut false);
            let cells = self.cells.iter().map(|cell| Cell {
                area: cell.area.clone(),
                outcomes: compose(&items, &cell.area, vec![self.base.clone()]),
            });
            let ground = Self {
                cells: cells.collect(),
                sure: self.sure,
                vague_mask: None,
                items: Vec::new(),
                base: self.base.clone(),
                chain: Vec::new(),
            };
            ground.judge(ink, threshold, is_whole)
        };
        if !matches!(judge(0), Verdict::Pass) {
            return None;
        }
        // With `passes` layers it does not fail, with `fails` layers it does.
        let (mut passes, mut fails) = (0, above.len());
        while fails - passes > 1 {
            let middle = usize::midpoint(passes, fails);
            if matches!(judge(middle), Verdict::Fail(_)) {
                fails = middle;
            } else {
                passes = middle;
            }
        }
        above.get(passes).copied()
    }
}

/// The issues of each text occurrence that has any; copies of one text have equal issues.
pub(crate) type ContrastByOccurrence = BTreeMap<OccurrenceId, Vec<LintIssue>>;

/// The issues of every text in `scope`.
pub(crate) fn contrast_issues(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    scope: Option<&LintScope>,
) -> ContrastByOccurrence {
    let rule = ContrastRule::new(doc, resolved);
    let mut found = ContrastByOccurrence::new();
    for (occ_id, inst) in &resolved.instances {
        let is_covered = || scope.is_none_or(|s| s.covers(occ_id, inst.source_node_id.as_str()));
        if is_covered() {
            let issues = rule.check(occ_id, inst, source_index);
            if !issues.is_empty() {
                found.insert(occ_id.clone(), issues);
            }
        }
    }
    found
}

impl<'a> ContrastRule<'a> {
    pub(crate) fn new(doc: &'a AkDesignDocument, resolved: &'a ResolvedView) -> Self {
        Self {
            doc,
            resolved,
            scene: OnceCell::new(),
            drawn_ancestry: RefCell::new(HashMap::new()),
            backdrop_by_parent: RefCell::new(HashMap::new()),
        }
    }

    fn has_visible_ancestors(&self, occ_id: &OccurrenceId) -> bool {
        let Some(inst) = self.resolved.instances.get(occ_id) else {
            return true;
        };
        let Some((parent_occ, parent_source, parent_node)) =
            parent_step(occ_id, &inst.source_node_id, self.doc, self.resolved)
        else {
            return true;
        };
        if parent_occ == *occ_id {
            return true;
        }
        self.is_drawn_with_ancestors(parent_occ, parent_source, parent_node)
    }

    fn is_drawn_with_ancestors(
        &self,
        occ: OccurrenceId,
        source: &NodeId,
        node: &NodeRecord,
    ) -> bool {
        if let Some(&visible) = self.drawn_ancestry.borrow().get(&occ) {
            return visible;
        }
        // Breaks cycles in malformed views without evaluating the same ancestor twice.
        self.drawn_ancestry.borrow_mut().insert(occ.clone(), true);
        let visible = drawn_opacity(&occ, node, self.resolved) > 0.0
            && parent_step(&occ, source, self.doc, self.resolved).is_none_or(
                |(parent_occ, parent_source, parent_node)| {
                    self.is_drawn_with_ancestors(parent_occ, parent_source, parent_node)
                },
            );
        self.drawn_ancestry.borrow_mut().insert(occ, visible);
        visible
    }

    fn backdrop_for(&self, occ_id: &OccurrenceId) -> (Option<ColorRgba>, bool) {
        let parent = self
            .resolved
            .instances
            .get(occ_id)
            .and_then(|inst| inst.parent.as_ref())
            .filter(|parent| *parent != occ_id);
        if let Some(parent) = parent
            && let Some(&cached) = self.backdrop_by_parent.borrow().get(parent)
        {
            return cached;
        }
        let (ancestors, page) = collect_ancestors_and_backdrop(occ_id, self.doc, self.resolved);
        let is_unplaced = is_unknown_backdrop(&ancestors, page, self.doc, self.resolved);
        if let Some(parent) = parent {
            self.backdrop_by_parent
                .borrow_mut()
                .insert(parent.clone(), (page, is_unplaced));
        }
        (page, is_unplaced)
    }

    fn scene(&self) -> &Scene<'a> {
        self.scene
            .get_or_init(|| Scene::new(self.doc, self.resolved))
    }

    /// Judges `inst` if it is a text that is drawn, whatever is stored beside its tokens.
    pub(crate) fn check(
        &self,
        occ_id: &OccurrenceId,
        inst: &ExpandedInstance,
        source_index: Option<&ProjectSourceIndex>,
    ) -> Vec<LintIssue> {
        let mut issues = Vec::new();
        let node = &inst.effective_node;
        if node.kind != NodeKind::Text {
            return issues;
        }
        let drawn = drawn_node(occ_id, node, self.resolved);
        let Some(text) = &drawn.text else {
            return issues;
        };
        if !drawn.visible
            || drawn.opacity <= 0.0
            || text.content.trim().is_empty()
            || !self.has_visible_ancestors(occ_id)
        {
            return issues;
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
            return issues;
        }
        let colors: Vec<ColorRgba> = parts.iter().map(|part| part.color).collect();
        let ground = match self.ground(occ_id, inst, &colors) {
            Ok(Some(ground)) => ground,
            // Clipped away or masked out entirely.
            Ok(None) => return issues,
            Err(cause) => {
                report(LintSeverity::Info, undetermined(&self.explain(cause)), None);
                return issues;
            }
        };

        let is_whole = parts.len() == 1;
        let mut causes: Vec<Cause> = Vec::new();
        for (ink, part) in parts.iter().enumerate() {
            let threshold = required_contrast_ratio(part.font_size, part.weight);
            match ground.judge(ink, threshold, is_whole) {
                Verdict::Pass => {}
                Verdict::Fail(mut failure) => {
                    if failure.hidden_by.is_none() {
                        failure.dimmed_by = ground.dimming_layer(ink, threshold, is_whole);
                    }
                    // Nobody has to read what an open dialog or drawer hides entirely.
                    let severity = match failure.hidden_by {
                        Some((_, true)) => LintSeverity::Warning,
                        _ => LintSeverity::Error,
                    };
                    let (message, hint) = self.failure(&node.name, part, &failure);
                    report(severity, message, Some(hint));
                }
                Verdict::Unknown(cause) if cause.reason == UNPLACED => {}
                Verdict::Unknown(cause) if causes.contains(&cause) => {}
                Verdict::Unknown(cause) => {
                    causes.push(cause);
                    report(LintSeverity::Info, undetermined(&self.explain(cause)), None);
                }
            }
        }
        issues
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
        let (layer, effect) = match (failure.hidden_by, failure.dimmed_by) {
            (Some((layer, true)), _) => (layer, "covers it"),
            (Some((layer, false)), _) => (layer, "covers part of it"),
            (None, Some(layer)) => (layer, "lies over it and lowers the contrast"),
            (None, None) => {
                let hint = format!(
                    "Adjust foreground or background {target} to achieve at least {threshold:.1}:1 contrast"
                );
                return (message, hint);
            }
        };
        let cover = self.scene().name(layer);
        let _ = write!(message, ": layer `{cover}` {effect}");
        (
            message,
            format!("Move the text above `{cover}`, or move `{cover}` away from it"),
        )
    }

    /// The colours of the drawn `text`: that of the node where a letter shows it, and that of each run.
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
        let [w, h] = place.size;
        let is_on_path = inst.effective_node.kind == NodeKind::TextPath;
        let outer = if is_on_path {
            [0.0, 0.0, w, h]
        } else {
            ink.outer
        };
        let Some(mut area) = Area::of_box(place.world, outer) else {
            return Ok(None);
        };
        let has_sure = !is_on_path && is_upright(place.world);
        let sure = has_sure.then(|| world_edges(place.world, ink.sure));

        let chain: Vec<usize> = std::iter::successors(Some(at), |&at| scene.parent(at)).collect();
        let mut vague_mask = None;
        // Without layout nothing says which siblings touch the text, so only its ancestors count.
        if place.has_box {
            for &layer in &chain {
                let clip = (layer != at)
                    .then(|| scene.look(layer).clip.as_ref())
                    .flatten();
                let over = scene.mask_over(layer);
                let mask = over.and_then(|mask| scene.look(mask).mask.as_ref());
                if matches!(mask, Some(Shape::Vague(_))) {
                    vague_mask = over;
                }
                for shape in clip.into_iter().chain(mask) {
                    let Some(shown) = area.within_shape(shape) else {
                        return Ok(None);
                    };
                    area = shown;
                }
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
            let [mut below, above] = scene.around(layer, area.bounds());
            below.append(&mut items);
            below.extend(above);
            items = below;
        }

        let (page, is_unplaced) = self.backdrop_for(occ_id);
        let unknown = is_unplaced.then(|| lost(UNPLACED));
        let base = Outcome::base(page.unwrap_or(OPAQUE_WHITE), unknown);
        let cells = cells(&items, &area)
            .ok_or_else(|| lost("too many layers touch the text"))?
            .into_iter()
            .map(|area| Cell {
                outcomes: compose(&items, &area, vec![base.clone()]),
                area,
            })
            .collect();
        Ok(Some(Ground {
            cells,
            sure,
            vague_mask,
            items,
            base,
            chain,
        }))
    }
}

/// Cuts `area` along the sides of the layers; `None` for too many of them.
fn cells(items: &[Item], area: &Area) -> Option<Vec<Area>> {
    let bounds = area.bounds();
    let (mut xs, mut ys) = (vec![bounds[0], bounds[2]], vec![bounds[1], bounds[3]]);
    collect_cuts(items, bounds, &mut xs, &mut ys);
    for sides in [&mut xs, &mut ys] {
        sides.sort_by(f32::total_cmp);
        sides.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    }
    if (xs.len() - 1) * (ys.len() - 1) > MAX_CELLS {
        return None;
    }
    let mut cells: Vec<Area> = Vec::new();
    for y in ys.windows(2) {
        let row = xs.windows(2).map(|x| [x[0], y[0], x[1], y[1]]);
        cells.extend(row.filter_map(|edges| area.within_edges(edges)));
    }
    let is_wide = |cell: &Area| {
        let [left, top, right, bottom] = cell.bounds();
        right - left >= SLIVER && bottom - top >= SLIVER
    };
    if cells.iter().any(is_wide) {
        cells.retain(is_wide);
    } else if cells.is_empty() {
        cells.push(area.clone());
    }
    Some(cells)
}
