//! Composites the layers over one uniform area, once with the text and once without it.

use std::rc::Rc;

use crate::ir::ColorRgba;

use super::area::Area;
use super::shape::{Coverage, Edges, Shape};
use super::{composite_over, scale_alpha};

/// More ways than this in which partly covering layers may combine are not told apart.
const MAX_OUTCOMES: usize = 64;
/// Alpha from which a layer hides what is below it.
const OPAQUE: f32 = 0.995;
/// Alpha up to which a layer shows nothing.
const CLEAR: f32 = 0.002;

const TRANSPARENT: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// Why a colour is not known, and the layer that causes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Cause {
    pub reason: &'static str,
    pub layer: Option<usize>,
}

/// What a paint puts on a pixel.
#[derive(Debug, Clone)]
pub(super) enum Source {
    /// Any of these colours, depending on the place.
    Colors(Rc<[ColorRgba]>),
    Unknown(&'static str),
}

#[derive(Debug, Clone)]
pub(super) enum Item {
    Paint {
        source: Source,
        layer: usize,
    },
    /// The text that is judged, in each of its colours.
    Ink(Rc<[ColorRgba]>),
    Group(Group),
}

/// Layers composited on their own before they go onto what is below them.
#[derive(Debug, Clone)]
pub(super) struct Group {
    pub layer: usize,
    pub opacity: f32,
    /// Why the result is unknown wherever the group paints, such as a blend mode.
    pub spoiled: Option<&'static str>,
    pub cover: Shape,
    pub items: Vec<Item>,
}

/// One colour that a pixel may have.
#[derive(Debug, Clone)]
pub(super) struct Outcome {
    pub bg: ColorRgba,
    /// Per colour of the text; empty below it.
    pub fg: Vec<ColorRgba>,
    pub unknown: Option<Cause>,
    /// The layer that hides the text.
    pub hidden_by: Option<usize>,
    /// The layer that gives the background most of its colour.
    pub top: Option<usize>,
    /// The layer that may cover this place and here does not.
    pub left_open_by: Option<usize>,
}

impl Outcome {
    pub(super) fn base(bg: ColorRgba, unknown: Option<Cause>) -> Self {
        Self {
            bg,
            fg: Vec::new(),
            unknown,
            hidden_by: None,
            top: None,
            left_open_by: None,
        }
    }

    fn paint(color: ColorRgba, layer: usize) -> Self {
        Self {
            top: Some(layer),
            ..Self::base(color, None)
        }
    }

    fn is_clear(&self) -> bool {
        self.unknown.is_none() && self.fg.is_empty() && self.bg.a <= CLEAR
    }

    fn spoil(&mut self, cause: Cause) {
        if !self.is_clear() {
            self.unknown.get_or_insert(cause);
        }
    }

    fn under(&self, above: &Self, opacity: f32) -> Self {
        if above.is_clear() {
            return self.clone();
        }
        let bg = scale_alpha(above.bg, opacity);
        let hides = bg.a >= OPAQUE;
        let inks = self.fg.len().max(above.fg.len());
        let fg = (0..inks).map(|ink| {
            let below = if above.fg.is_empty() {
                self.fg[ink]
            } else {
                self.bg
            };
            let top = above.fg.get(ink).copied().unwrap_or(above.bg);
            composite_over(scale_alpha(top, opacity), below)
        });
        Self {
            fg: fg.collect(),
            bg: composite_over(bg, self.bg),
            unknown: above.unknown.or(self.unknown.filter(|_| !hides)),
            hidden_by: if !above.fg.is_empty() {
                above.hidden_by
            } else if hides && !self.fg.is_empty() && above.unknown.is_none() {
                above.top
            } else {
                self.hidden_by
            },
            top: if hides {
                above.top
            } else {
                self.top.or(above.top)
            },
            left_open_by: above.left_open_by.or(self.left_open_by.filter(|_| !hides)),
        }
    }

    fn looks_like(&self, other: &Self) -> bool {
        let is_near = |a: &ColorRgba, b: &ColorRgba| {
            [(a.r, b.r), (a.g, b.g), (a.b, b.b), (a.a, b.a)]
                .iter()
                .all(|(a, b)| (a - b).abs() < 1.0 / 512.0)
        };
        if self.unknown.is_some() || other.unknown.is_some() {
            return self.unknown == other.unknown && self.fg.len() == other.fg.len();
        }
        self.hidden_by == other.hidden_by
            && self.fg.len() == other.fg.len()
            && is_near(&self.bg, &other.bg)
            && self.fg.iter().zip(&other.fg).all(|(a, b)| is_near(a, b))
    }
}

fn push_new(outcomes: &mut Vec<Outcome>, outcome: Outcome) {
    if !outcomes.iter().any(|known| known.looks_like(&outcome)) {
        outcomes.push(outcome);
    }
}

/// Puts any of `above` on any of `below`; `keeps_below` where the layer may leave the place open.
fn stack(
    below: &[Outcome],
    above: &[Outcome],
    opacity: f32,
    keeps_below: bool,
    layer: usize,
) -> Vec<Outcome> {
    let mut out = Vec::with_capacity(below.len());
    if keeps_below {
        out.extend(below.iter().map(|base| Outcome {
            left_open_by: Some(layer),
            ..base.clone()
        }));
    }
    for base in below {
        for top in above {
            push_new(&mut out, base.under(top, opacity));
        }
    }
    if out.len() > MAX_OUTCOMES {
        let mut unknown = out.swap_remove(out.len() - 1);
        unknown.unknown = Some(Cause {
            reason: "too many layers cover it in part",
            layer: Some(layer),
        });
        out = vec![unknown];
    }
    out
}

/// Paints `items` in order onto every one of `outcomes`.
pub(super) fn compose(items: &[Item], area: &Area, mut outcomes: Vec<Outcome>) -> Vec<Outcome> {
    for item in items {
        outcomes = match item {
            Item::Paint { source, layer } => {
                let above: Vec<Outcome> = match source {
                    Source::Colors(colors) => colors
                        .iter()
                        .map(|&color| Outcome::paint(color, *layer))
                        .collect(),
                    Source::Unknown(reason) => {
                        let layer = Some(*layer);
                        vec![Outcome::base(TRANSPARENT, Some(Cause { reason, layer }))]
                    }
                };
                stack(&outcomes, &above, 1.0, false, *layer)
            }
            Item::Ink(inks) => {
                let mut above = Outcome::base(TRANSPARENT, None);
                above.fg = inks.to_vec();
                outcomes
                    .iter()
                    .map(|base| base.under(&above, 1.0))
                    .collect()
            }
            Item::Group(group) => {
                let coverage = group.cover.coverage(area);
                if coverage == Coverage::None {
                    continue;
                }
                let is_plain = group.opacity >= 1.0 && group.spoiled.is_none();
                if is_plain && coverage == Coverage::Full {
                    compose(&group.items, area, outcomes)
                } else {
                    let empty = vec![Outcome::base(TRANSPARENT, None)];
                    let mut above = compose(&group.items, area, empty);
                    if let Some(reason) = group.spoiled {
                        let layer = Some(group.layer);
                        above
                            .iter_mut()
                            .for_each(|outcome| outcome.spoil(Cause { reason, layer }));
                    }
                    let is_partial = coverage == Coverage::Partial;
                    stack(&outcomes, &above, group.opacity, is_partial, group.layer)
                }
            }
        };
    }
    outcomes
}

/// Adds the layers painted onto the text to `above`, lowest first, without those in `chain`, which hold the text.
pub(super) fn collect_above(items: &[Item], chain: &[usize], above: &mut Option<Vec<usize>>) {
    for item in items {
        match item {
            Item::Ink(_) => *above = Some(Vec::new()),
            Item::Group(group) => collect_above(&group.items, chain, above),
            Item::Paint { layer, .. } => {
                if let Some(above) = above
                    && !chain.contains(layer)
                    && !above.contains(layer)
                {
                    above.push(*layer);
                }
            }
        }
    }
}

/// The items without what the `dropped` layers paint onto the text.
pub(super) fn without(items: &[Item], dropped: &[usize], is_above: &mut bool) -> Vec<Item> {
    let kept = items.iter().filter_map(|item| match item {
        Item::Ink(_) => {
            *is_above = true;
            Some(item.clone())
        }
        Item::Paint { layer, .. } => (!*is_above || !dropped.contains(layer)).then(|| item.clone()),
        Item::Group(group) => Some(Item::Group(Group {
            items: without(&group.items, dropped, is_above),
            ..group.clone()
        })),
    });
    kept.collect()
}

/// Collects the sides of every layer that may part `area` into several colours.
pub(super) fn collect_cuts(items: &[Item], area: Edges, xs: &mut Vec<f32>, ys: &mut Vec<f32>) {
    for item in items {
        let Item::Group(group) = item else { continue };
        for [left, top, right, bottom] in group.cover.cuts().into_iter().flatten() {
            xs.extend(
                [left, right]
                    .iter()
                    .filter(|x| **x > area[0] && **x < area[2]),
            );
            ys.extend(
                [top, bottom]
                    .iter()
                    .filter(|y| **y > area[1] && **y < area[3]),
            );
        }
        collect_cuts(&group.items, area, xs, ys);
    }
}
