//! How far the unkept layers below a target reach on their page, folded from the boxes of all records in them.
use crate::ir::{
    BindingField, Effect, EffectKind, NodeKind, NodeRecord, StrokeAlign, Transform2D,
    UnloadedLayer, effective_binding,
};
use crate::kiwi::convert::page_layers::is_placed;
use crate::kiwi::schema_table::KiwiValue;
use crate::layout::{
    build_local_transform2d, compose_transform2d, compute_transformed_render_bounds,
    transformed_rect_aabb,
};

type Bounds = [f32; 4];

/// What one record adds to its layer.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Part {
    Unread,
    /// Neither it nor anything below it adds to the layer.
    Cut,
    /// Its place or visibility is not known.
    Unknown,
    Drawn(Drawn),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Drawn {
    /// To the parent.
    transform: Transform2D,
    /// Frame clip box in the record's own local space.
    clip_rect: Bounds,
    /// The box with its strokes, in the space of the record.
    ink: Bounds,
    /// How far the drawn effects reach beyond `ink` on each side, on the page.
    grown: Bounds,
    /// How far a `GLASS` effect on this record reads the backdrop in local units.
    glass_reach: f32,
    /// How far a layer blur spreads what lies below the record.
    blur: f32,
    clips: bool,
    /// An instance, whose content is stored elsewhere.
    has_unread_content: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Item {
    pub(crate) record: u32,
    /// `None` for the layer on the page.
    pub(crate) parent: Option<u32>,
    pub(crate) part: Part,
    /// Whether it belongs to a target itself and not to a layer below one.
    pub(crate) is_target: bool,
}

impl Item {
    pub(super) fn layer(record: u32, is_target: bool) -> Self {
        Self {
            record,
            parent: None,
            part: Part::Unread,
            is_target,
        }
    }

    pub(super) fn under(parent: &Self, record: u32) -> Self {
        Self {
            record,
            parent: Some(parent.record),
            part: Part::Unread,
            is_target: parent.is_target,
        }
    }

    /// `items` are sorted by record.
    fn parent<'a>(&self, items: &'a [Self]) -> Option<&'a Self> {
        let at = items.binary_search_by_key(&self.parent?, |item| item.record);
        at.ok().map(|at| &items[at])
    }

    /// Whether the parent, if it is read already, hides or clips this record.
    pub(super) fn is_cut_by_parent(&self, items: &[Self]) -> bool {
        self.parent(items).is_some_and(|parent| match parent.part {
            Part::Unread => false,
            Part::Cut | Part::Unknown => true,
            // Target descendants inside clipping frames may still carry GLASS read reach beyond the clip.
            Part::Drawn(drawn) => drawn.clips && !self.is_target,
        })
    }
}

impl Part {
    pub(super) fn of(
        fields: &KiwiValue,
        node: &NodeRecord,
        is_layer: bool,
        glass_reach: f32,
    ) -> Self {
        // A bound value may differ from the stored one, which is that of a single mode.
        let is_bound = |field| effective_binding(&node.variable_bindings.fields, field).is_some();
        let is_shown = node.visible && node.opacity > 0.0;
        let can_show = (node.visible || is_bound(BindingField::Visible))
            && (node.opacity > 0.0 || is_bound(BindingField::Opacity));
        // As for loaded layers, a mask on the page draws nothing itself.
        if !can_show || (is_layer && node.is_mask) {
            return Self::Cut;
        }
        if !is_placed(fields) || !(is_shown || is_layer) {
            return Self::Unknown;
        }
        Self::Drawn(Drawn::of(node, glass_reach))
    }
}

impl Drawn {
    fn of(node: &NodeRecord, glass_reach: f32) -> Self {
        let mut bare = NodeRecord {
            kind: node.kind,
            strokes: node.strokes.clone(),
            stroke_weights: node.stroke_weights,
            ..NodeRecord::default()
        };
        if node.kind == NodeKind::Vector {
            // An open path has its stroke centred, and whether it is open is not read.
            let strokes = bare.strokes.iter_mut();
            strokes
                .filter(|stroke| stroke.align == StrokeAlign::Inside)
                .for_each(|stroke| stroke.align = StrokeAlign::Center);
        }
        let (width, height) = (node.width, node.height);
        let bounds = |node: &NodeRecord, children: &[(f32, f32, f32, f32)]| {
            let identity = Transform2D::identity();
            let (x, y, w, h) =
                compute_transformed_render_bounds(node, identity, width, height, children);
            [x, y, x + w, y + h]
        };
        let ink = bounds(&bare, &[]);
        let is_blur = |effect: &&Effect| {
            matches!(effect.kind, EffectKind::LayerBlur { .. })
                || crate::ir::ProgressiveBlur::of(&effect.kind).is_some_and(|pb| !pb.is_background)
                || crate::ir::active_texture_output_reach(&effect.kind) > 0.0
        };
        bare.effects = node.effects.iter().filter(is_blur).cloned().collect();
        let blur = ink[0] - bounds(&bare, &[])[0];
        bare.effects.clone_from(&node.effects);
        let outer = bounds(&bare, &[]);
        let (x, y) = (node.transform.m02, node.transform.m12);
        Self {
            transform: build_local_transform2d(x, y, width, height, node),
            clip_rect: [0.0, 0.0, width.max(0.0), height.max(0.0)],
            ink,
            grown: [0, 1, 2, 3].map(|side| (outer[side] - ink[side]).abs()),
            glass_reach,
            blur,
            clips: node.clips_content,
            has_unread_content: node.kind == NodeKind::Instance && !node.clips_content,
        }
    }
}

/// Sets how far each of `layers` reaches; both lists are sorted by record.
pub(super) fn reach_of_layers(items: &[Item], layers: &mut [(u32, UnloadedLayer)]) {
    for item in items {
        if item.is_target
            && let Part::Drawn(drawn) = item.part
            && drawn.glass_reach > 0.0
            && let Some((root_record, read_box)) = glass_read_box(item, drawn, items)
            && let Ok(at) = layers.binary_search_by_key(&root_record, |(record, _)| *record)
        {
            let layer = &mut layers[at].1;
            layer.bounds = Some(layer.bounds.map_or(read_box, |all| union(all, read_box)));
        }
        let mut transform = match item.part {
            Part::Unread | Part::Cut => continue,
            Part::Unknown => Transform2D::identity(),
            Part::Drawn(drawn) => drawn.transform,
        };
        let (mut top, mut blur, mut cut) = (item, 0.0, false);
        while let Some(parent) = top.parent(items) {
            match parent.part {
                Part::Drawn(drawn) if !drawn.clips => {
                    transform = compose_transform2d(drawn.transform, transform);
                    blur += drawn.blur;
                }
                _ => {
                    cut = true;
                    break;
                }
            }
            top = parent;
        }
        if cut {
            continue;
        }
        let layer = layers.binary_search_by_key(&top.record, |(record, _)| *record);
        let Ok(layer) = layer.map(|at| &mut layers[at].1) else {
            continue;
        };
        let Part::Drawn(drawn) = item.part else {
            layer.may_reach_further = true;
            continue;
        };
        layer.may_reach_further |= drawn.has_unread_content;
        let [x0, y0, x1, y1] = drawn.ink;
        let (x0, y0, x1, y1) = transformed_rect_aabb(transform, x0, y0, x1, y1);
        let [left, top, right, bottom] = drawn.grown.map(|side| side + blur);
        let own = [x0 - left, y0 - top, x1 + right, y1 + bottom];
        layer.bounds = Some(layer.bounds.map_or(own, |all| union(all, own)));
    }
}

/// Page-space backdrop box read by a target `GLASS` record after clipping its visible ink to clipping ancestors.
fn glass_read_box(item: &Item, drawn: Drawn, items: &[Item]) -> Option<(u32, Bounds)> {
    let mut visible = drawn.ink;
    let mut step_ts = drawn.transform;
    let mut total_ts = drawn.transform;
    let mut top = item;
    while let Some(parent) = top.parent(items) {
        let Part::Drawn(p) = parent.part else {
            return None;
        };
        if p.clips {
            let (x0, y0, x1, y1) =
                transformed_rect_aabb(step_ts, visible[0], visible[1], visible[2], visible[3]);
            visible = intersect([x0, y0, x1, y1], p.clip_rect)?;
            step_ts = p.transform;
        } else {
            step_ts = compose_transform2d(p.transform, step_ts);
        }
        total_ts = compose_transform2d(p.transform, total_ts);
        top = parent;
    }
    let (x0, y0, x1, y1) =
        transformed_rect_aabb(step_ts, visible[0], visible[1], visible[2], visible[3]);
    let sx = total_ts.m00.hypot(total_ts.m10);
    let sy = total_ts.m01.hypot(total_ts.m11);
    let scale = sx.max(sy).max(1.0);
    let reach = drawn.glass_reach * scale;
    if !reach.is_finite() {
        return None;
    }
    Some((top.record, [x0 - reach, y0 - reach, x1 + reach, y1 + reach]))
}

fn intersect(a: Bounds, b: Bounds) -> Option<Bounds> {
    let out = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (out[0] < out[2] && out[1] < out[3]).then_some(out)
}

pub(super) fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn union(a: Bounds, b: Bounds) -> Bounds {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}
