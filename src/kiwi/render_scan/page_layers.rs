//! Reads, of the page layers below a target that are not kept, what tells whether a background blur meets them.
use crate::error::DesignResult;
use crate::ir::{
    Effect, EffectKind, GlassEffect, NodeId, NodeKind, UnloadedLayer, UnloadedLayers, WireGuid,
    is_glass_effect,
};
use crate::kiwi::convert::page_layers::LayerProjector;
use crate::kiwi::schema_table::{
    FieldSelection, KiwiSchema, SchemaIndex, alloc_exact_vec_budgeted, decode_selected_exact,
    push_budgeted,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::raster::exact::glass::GlassParams;

use super::closure::KeptRecords;
use super::layer_reach::{Item, Part, overlaps, reach_of_layers};
use super::skeleton::{RecordClass, Skeleton};

/// Name, visibility and all that moves the edges of a layer, but none of its content.
const LAYER_FIELDS: &[&str] = &[
    "type",
    "name",
    "visible",
    "opacity",
    "size",
    "transform",
    "mask",
    "variableConsumptionMap",
    "parameterConsumptionMap",
    "effects",
    "frameMaskDisabled",
    "resizeToFit",
    "strokePaints.type",
    "strokePaints.visible",
    "strokeWeight",
    "strokeAlign",
    "strokeCap",
    "strokeJoin",
    "miterLimit",
    "borderStrokeWeightsIndependent",
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
];

/// The layers below the topmost of `roots` on each page that are not kept whole, each with all records under it, and those roots if there are any.
///
/// Sorted by record and each only once, although several targets may share a root; empty if no kept record has a background blur.
pub(super) fn layers_below(
    skeleton: &Skeleton,
    roots: &[u32],
    kept: &KeptRecords,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<Item>, MemoryReservation)> {
    let mut reservation = budget.try_reserve(0)?;
    let mut below: Vec<Item> = Vec::new();
    let mut records = kept.records.iter();
    if !records.any(|&record| skeleton.node(record).blurs_backdrop) {
        return Ok((below, reservation));
    }
    // In the order of `children_by_parent` in the import.
    let place = |record: u32| (skeleton.position_of(record), skeleton.node(record).guid);
    let is_first = |at: usize| !roots[..at].contains(&roots[at]);
    for (at, &root) in roots.iter().enumerate() {
        let page = skeleton.parent_of(root).filter(|&at| skeleton.is_page(at));
        let shares_page = |&other: &u32| skeleton.parent_of(other) == page;
        let Some(page) = page.filter(|_| !roots[..at].iter().any(&shares_page)) else {
            continue;
        };
        let on_page = (0..roots.len())
            .filter(|at| is_first(*at))
            .map(|at| roots[at]);
        let on_page = on_page.filter(shares_page);
        let top = on_page.clone().map(place).max();
        let first_on_page = below.len();
        for &layer in skeleton.children_of(page) {
            let is_root = roots.contains(&layer);
            let is_scene = skeleton.node(layer).class == RecordClass::Scene;
            if is_root || !is_scene || Some(place(layer)) >= top {
                continue;
            }
            let first = below.len();
            let layer = Item::layer(layer, false);
            push_tree(skeleton, layer, &mut below, budget, &mut reservation)?;
            // One that is needed elsewhere may be kept without its children.
            if below[first..]
                .iter()
                .all(|item| kept.contains_record(item.record))
            {
                below.truncate(first);
            }
        }
        if below.len() > first_on_page {
            for root in on_page {
                let root = Item::layer(root, true);
                push_tree(skeleton, root, &mut below, budget, &mut reservation)?;
            }
        }
    }
    below.sort_unstable_by_key(|item| item.record);
    Ok((below, reservation))
}

fn push_tree(
    skeleton: &Skeleton,
    top: Item,
    items: &mut Vec<Item>,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let mut next = items.len();
    push_budgeted(items, top, usize::MAX, budget, reservation)?;
    while let Some(parent) = items.get(next).copied() {
        next += 1;
        for &child in skeleton.children_of(parent.record) {
            let item = Item::under(&parent, child);
            push_budgeted(items, item, usize::MAX, budget, reservation)?;
        }
    }
    Ok(())
}

/// What the second pass found below the targets.
pub(super) struct FoundLayers {
    /// All that may be seen, with their charge.
    pub(super) layers: (UnloadedLayers, MemoryReservation),
    /// Those that a target above them overlaps, whose background blurs may so show them.
    pub(super) met: Vec<WireGuid>,
    /// Records that the pass did not come across.
    pub(super) missing: usize,
}

/// Takes the layers out of the records of the second pass.
pub(super) struct LayerReader<'a> {
    schema: &'a KiwiSchema,
    scale: Option<f32>,
    index: SchemaIndex<'a>,
    fields: FieldSelection,
    projector: LayerProjector<'a>,
    items: Vec<Item>,
    /// How many of `items` are read.
    read: usize,
    /// Records of the targets that state a background blur, shown or not.
    glasses: Vec<u32>,
    /// Whether a background blur that shows was found, or one whose node lies elsewhere.
    has_glass: bool,
    /// By record; the name and visibility come from the record, the rest from the skeleton.
    layers: Vec<(u32, UnloadedLayer)>,
    budget: &'a RequestMemoryBudget,
    limits: &'a DesignLimits,
    _reservation: MemoryReservation,
    _schema_reservation: MemoryReservation,
}

impl<'a> LayerReader<'a> {
    /// `None` when `kept` asks for no layer, so that a target without a background blur pays nothing.
    pub(super) fn new(
        schema: &'a KiwiSchema,
        skeleton: &Skeleton,
        kept: &mut KeptRecords,
        scale: Option<f32>,
        (budget, limits): (&'a RequestMemoryBudget, &'a DesignLimits),
    ) -> DesignResult<Option<Self>> {
        let (items, mut reservation) = kept.take_layers_below(budget)?;
        if items.is_empty() {
            return Ok(None);
        }
        let _schema_reservation = budget.try_reserve(SchemaIndex::estimated_bytes(schema))?;
        let id_of = |guid: WireGuid| match skeleton.semantic_ids.get(&guid) {
            Some(id) => NodeId::from(id.clone()),
            None => NodeId::new(guid.to_string()),
        };
        let tops = || items.iter().filter(|item| item.parent.is_none());
        let states_blur = |record: &u32| skeleton.node(*record).blurs_backdrop;
        let of_target = |record: &u32| {
            let at = items.binary_search_by_key(record, |item| item.record);
            at.is_ok_and(|at| items[at].is_target)
        };
        let blurs = kept.records.iter().copied().filter(states_blur);
        let (glasses, elsewhere): (Vec<u32>, Vec<u32>) = blurs.partition(of_target);
        let mut layers = alloc_exact_vec_budgeted(tops().count(), budget, &mut reservation)?;
        for item in tops() {
            let node = skeleton.node(item.record);
            let layer = UnloadedLayer {
                page: id_of(node.parent.unwrap_or_default()),
                order_key: skeleton.position_of(item.record).to_owned(),
                guid: node.guid,
                id: id_of(node.guid),
                name: String::new(),
                bounds: None,
                may_be_hidden: false,
                may_reach_further: false,
            };
            layers.push((item.record, layer));
        }
        Ok(Some(Self {
            schema,
            scale,
            index: SchemaIndex::new(schema),
            fields: FieldSelection::new(schema, "NodeChange", LAYER_FIELDS)?,
            projector: LayerProjector::new(schema, limits),
            items,
            read: 0,
            glasses,
            has_glass: !elsewhere.is_empty(),
            layers,
            budget,
            limits,
            _reservation: reservation,
            _schema_reservation,
        }))
    }

    pub(super) fn push_record(&mut self, bytes: &[u8], record_order: u32) -> DesignResult<()> {
        let Some(&item) = self.items.get(self.read) else {
            return Ok(());
        };
        if item.record != record_order {
            return Ok(());
        }
        let is_cut = item.is_cut_by_parent(&self.items);
        self.read += 1;
        if is_cut {
            self.items[self.read - 1].part = Part::Cut;
            return Ok(());
        }
        let (budget, limits) = (self.budget, self.limits);
        let (index, fields) = (&self.index, &self.fields);
        let (nc, _nc_res) =
            decode_selected_exact(index, "NodeChange", fields, bytes, budget, limits)?;
        let node = self.projector.project(&nc, budget)?;
        if self.glasses.contains(&record_order) {
            let is_shown = |e: &Effect| {
                e.visible
                    && (matches!(e.kind, EffectKind::BackgroundBlur { .. })
                        || is_glass_effect(&e.kind)
                        || crate::ir::ProgressiveBlur::of(&e.kind)
                            .is_some_and(|pb| pb.is_background))
            };
            // The effects of an instance's content are stated in its overrides.
            self.has_glass |= node.kind == NodeKind::Instance
                || (node.visible && node.effects.iter().any(is_shown));
        }
        let glass_reach = if item.is_target {
            target_glass_reach(self.schema, &node, self.scale)
        } else {
            0.0
        };
        let is_layer = item.parent.is_none();
        self.items[self.read - 1].part = Part::of(&nc, &node, is_layer, glass_reach);
        let at = self
            .layers
            .binary_search_by_key(&record_order, |(record, _)| *record);
        if let Ok(at) = at {
            let layer = &mut self.layers[at].1;
            layer.may_be_hidden = !(node.visible && node.opacity > 0.0);
            layer.name = node.name;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> DesignResult<FoundLayers> {
        reach_of_layers(&self.items, &mut self.layers);
        let mut held = self.budget.try_reserve(0)?;
        let mut out = UnloadedLayers::default();
        let items = &self.items;
        let item_of = |record: u32| {
            let at = items.binary_search_by_key(&record, |item| item.record);
            at.ok().map(|at| items[at])
        };
        let is_target = |(record, _): &(u32, UnloadedLayer)| {
            item_of(*record).is_some_and(|item| item.is_target)
        };
        let (targets, layers): (Vec<_>, Vec<_>) = self.layers.into_iter().partition(is_target);
        let mut met = Vec::new();
        for (record, layer) in layers {
            if item_of(record).is_none_or(|item| matches!(item.part, Part::Cut)) {
                continue;
            }
            let shows_under = |(_, target): &(u32, UnloadedLayer)| {
                let boxes = layer.bounds.zip(target.bounds);
                target.page == layer.page
                    && layer.key() < target.key()
                    && boxes.is_some_and(|(layer, target)| overlaps(layer, target))
            };
            if self.has_glass && targets.iter().any(shows_under) {
                met.push(layer.guid);
            }
            out.push(layer, self.budget, &mut held)?;
        }
        out.sort();
        Ok(FoundLayers {
            layers: (out, held),
            met,
            missing: self.items.len() - self.read,
        })
    }
}

fn target_glass_reach(
    schema: &KiwiSchema,
    node: &crate::ir::NodeRecord,
    scale: Option<f32>,
) -> f32 {
    let mut reach = 0.0_f64;
    for effect in node.effects.iter().filter(|e| e.visible) {
        if let Some(pb) = crate::ir::ProgressiveBlur::of(&effect.kind)
            .filter(|pb| pb.is_background && pb.max_radius() > 0.0)
        {
            reach = reach.max(
                crate::raster::exact::progressive_blur::progressive_bg_backdrop_reach_design(
                    pb.max_radius(),
                    std::f64::consts::SQRT_2,
                    scale,
                ),
            );
            continue;
        }
        let EffectKind::Exotic { kind, raw } = &effect.kind else {
            continue;
        };
        if kind != "GLASS" {
            continue;
        }
        let decoded = GlassEffect::from_metadata(raw)
            .or_else(|| GlassEffect::from_raw(schema, raw).ok().flatten());
        if let Some(glass) = decoded {
            let params = GlassParams {
                size: [node.width, node.height],
                corner_radii: [0.0; 4],
                depth: glass.depth,
                refraction: glass.refraction,
                dispersion: glass.dispersion,
                light: glass.light,
                angle_deg: glass.angle_deg,
                frost: glass.frost,
                bevel: glass.bevel,
                reflection: glass.reflection,
            };
            reach = reach.max(params.backdrop_reach_design(scale));
        }
    }
    reach as f32
}

#[cfg(test)]
mod tests {
    use super::super::skeleton::tests::fixture::{Record, list, object, scan};
    use super::super::{RenderScope, select_records};
    use super::*;
    use crate::kiwi::schema_table::KiwiValue;

    fn effects(kind: &str) -> KiwiValue {
        list([object([("type", KiwiValue::enum_named(kind))])])
    }

    fn blurred(record: Record) -> Record {
        record.with("effects", effects("BACKGROUND_BLUR"))
    }

    fn frame(id: u32, page: u32, position: &str) -> Record {
        Record::new(id, "FRAME").under(page, position)
    }

    /// Two pages, `1:1` and `1:2`, with `records` after them.
    fn below(records: impl IntoIterator<Item = Record>, targets: &[&str], whole: bool) -> Vec<u32> {
        let budget = RequestMemoryBudget::default();
        let pages = [
            Record::new(0, "DOCUMENT"),
            Record::new(1, "CANVAS").under(0, "!"),
            Record::new(2, "CANVAS").under(0, "\""),
        ];
        let skeleton = scan(pages.into_iter().chain(records), &budget);
        let scope = RenderScope::Targets {
            targets,
            whole_pages: whole,
            scale: Some(1.0),
        };
        let kept = select_records(&skeleton, scope, &budget).unwrap();
        let layers = kept.layers_below.iter();
        let layers = layers.filter(|item| item.parent.is_none() && !item.is_target);
        layers
            .map(|item| skeleton.node(item.record).guid.local_id)
            .collect()
    }

    fn two_pages() -> Vec<Record> {
        vec![
            frame(14, 1, "%"),
            blurred(frame(13, 1, "$")),
            frame(11, 1, "\""),
            frame(10, 1, "!"),
            frame(15, 10, "!"),
            frame(12, 1, "#").removed(),
            frame(20, 2, "!"),
            blurred(frame(21, 2, "\"")),
        ]
    }

    #[test]
    fn only_page_layers_under_the_topmost_target_are_read() {
        assert_eq!(below(two_pages(), &["1:13"], false), [11, 10]);
        assert_eq!(below(two_pages(), &["1:13", "1:11"], false), [10]);
        assert_eq!(below(two_pages(), &["1:21", "1:13"], false), [11, 10, 20]);
        assert!(below(two_pages(), &["1:13"], true).is_empty());
        assert!(below(two_pages(), &["1:1"], false).is_empty());
        assert!(below(two_pages(), &["1:14"], false).is_empty());
        assert!(below(two_pages(), &["nope"], false).is_empty());
    }

    #[test]
    fn a_blur_counts_wherever_a_kept_record_states_it() {
        let master = Record::new(30, "SYMBOL").under(2, "!");
        let instance = |id| frame(id, 1, "\"").instance_of(30);
        let of = |records: Vec<Record>| below(records, &["1:11"], false);
        let floor = || frame(10, 1, "!");
        assert!(of(vec![floor(), instance(11), master.clone()]).is_empty());
        assert_eq!(of(vec![floor(), instance(11), blurred(master)]), [10]);

        let row = |kind| {
            let row = object([("effects", effects(kind))]);
            frame(11, 1, "\"").with("symbolData", object([("symbolOverrides", list([row]))]))
        };
        assert_eq!(of(vec![floor(), row("BACKGROUND_BLUR")]), [10]);
        assert_eq!(of(vec![floor(), row("GLASS")]), [10]);
        for kind in ["FOREGROUND_BLUR", "DROP_SHADOW"] {
            assert!(of(vec![floor(), row(kind)]).is_empty(), "{kind}");
        }
    }

    #[test]
    fn progressive_bg_blur_target_reach_expands_to_touching_page_sibling() {
        let schema = KiwiSchema {
            defs: Vec::new(),
            defs_by_name: std::collections::BTreeMap::new(),
        };
        let mut glass = crate::ir::NodeRecord {
            width: 50.0,
            height: 60.0,
            ..crate::ir::NodeRecord::default()
        };
        glass.transform.m02 = 40.0;
        glass.transform.m12 = 10.0;
        glass.effects.push(Effect {
            visible: true,
            blend_mode: crate::ir::BlendMode::Normal,
            kind: crate::ir::ProgressiveBlur {
                is_background: true,
                start_radius: 0.0,
                end_radius: 16.0,
                start_offset: [0.5, 0.0],
                end_offset: [0.5, 1.0],
            }
            .into_effect(),
            color_token: None,
        });
        let reach = target_glass_reach(&schema, &glass, None);
        assert!(
            reach >= 4.0,
            "expected progressive bg reach >= 4, got {reach}"
        );
        let placed = object([
            (
                "size",
                object([("x", KiwiValue::Float(40.0)), ("y", KiwiValue::Float(80.0))]),
            ),
            (
                "transform",
                object([
                    ("m00", KiwiValue::Float(1.0)),
                    ("m01", KiwiValue::Float(0.0)),
                    ("m02", KiwiValue::Float(0.0)),
                    ("m10", KiwiValue::Float(0.0)),
                    ("m11", KiwiValue::Float(1.0)),
                    ("m12", KiwiValue::Float(0.0)),
                ]),
            ),
        ]);
        let mut sibling = crate::ir::NodeRecord {
            width: 40.0,
            height: 80.0,
            ..crate::ir::NodeRecord::default()
        };
        sibling.transform.m02 = 0.0;
        sibling.transform.m12 = 0.0;
        let mut items = vec![Item::layer(1, false), Item::layer(2, true)];
        items[0].part = Part::of(&placed, &sibling, true, 0.0);
        items[1].part = Part::of(&placed, &glass, true, reach);
        let blank = |id: u32| UnloadedLayer {
            page: NodeId::new("page"),
            order_key: format!("{id}"),
            guid: WireGuid::default(),
            id: NodeId::new(format!("n{id}")),
            name: String::new(),
            bounds: None,
            may_be_hidden: false,
            may_reach_further: false,
        };
        let mut layers = vec![(1, blank(1)), (2, blank(2))];
        reach_of_layers(&items, &mut layers);
        let strip_box = layers[0].1.bounds.expect("sibling bounds");
        let target_box = layers[1].1.bounds.expect("target bounds");
        assert!(
            overlaps(strip_box, target_box),
            "abutting sibling {strip_box:?} must overlap expanded target {target_box:?}"
        );
    }

    #[test]
    fn progressive_bg_blur_scoped_import_covers_downscaled_border_sibling() {
        let schema = KiwiSchema {
            defs: Vec::new(),
            defs_by_name: std::collections::BTreeMap::new(),
        };
        let mut glass = crate::ir::NodeRecord {
            width: 512.0,
            height: 512.0,
            ..crate::ir::NodeRecord::default()
        };
        glass.transform.m02 = 1024.0;
        glass.transform.m12 = 256.0;
        glass.effects.push(Effect {
            visible: true,
            blend_mode: crate::ir::BlendMode::Normal,
            kind: crate::ir::ProgressiveBlur {
                is_background: true,
                start_radius: 0.0,
                end_radius: 7.0,
                start_offset: [0.5, 0.0],
                end_offset: [0.5, 1.0],
            }
            .into_effect(),
            color_token: None,
        });
        let reach = target_glass_reach(&schema, &glass, None);
        assert!(
            reach >= 10.0,
            "scoped import reach for r=7 must cover downscaled 6..9 px outside glass, got {reach}"
        );
    }

    #[test]
    fn glass_scoped_import_covers_downscaled_border_sibling() {
        let schema = KiwiSchema {
            defs: Vec::new(),
            defs_by_name: std::collections::BTreeMap::new(),
        };
        let mut glass = crate::ir::NodeRecord {
            width: 100.0,
            height: 112.0,
            ..crate::ir::NodeRecord::default()
        };
        glass.transform.m02 = 80.0;
        glass.transform.m12 = 8.0;
        let mut map = std::collections::BTreeMap::new();
        map.insert("radius".to_owned(), crate::ir::PropertyValue::Float(1.0));
        glass.effects.push(Effect {
            visible: true,
            blend_mode: crate::ir::BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GLASS".to_owned(),
                raw: crate::ir::UnknownEffectRaw::from_metadata(crate::ir::PropertyValue::Object(
                    map,
                )),
            },
            color_token: None,
        });
        let reach = target_glass_reach(&schema, &glass, None);
        assert!(
            reach >= 12.0,
            "scoped import reach for frost=1 GLASS must cover downscaled page content 12 px away, got {reach}"
        );
    }
}
