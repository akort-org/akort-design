use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    Align, AutoLayout, ConstraintAxis, GridPlacement, GridTrack, Justify, LayoutMode, NodeId,
    NodeRecord, Padding, SizingMode, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;

use super::blob_table::GuidAllocator;
use super::utf::{fractional_position, guid_from_kiwi, guid_to_kiwi, is_unset_guid};

pub(super) fn constraint_from_wire(s: Option<&str>) -> ConstraintAxis {
    match s {
        Some("CENTER") => ConstraintAxis::Center,
        Some("MAX" | "FIXED_MAX") => ConstraintAxis::Max,
        Some("STRETCH") => ConstraintAxis::Stretch,
        Some("SCALE") => ConstraintAxis::Scale,
        _ => ConstraintAxis::Min,
    }
}

pub(super) fn constraint_to_wire(c: ConstraintAxis) -> &'static str {
    match c {
        ConstraintAxis::Min => "MIN",
        ConstraintAxis::Center => "CENTER",
        ConstraintAxis::Max => "MAX",
        ConstraintAxis::Stretch => "STRETCH",
        ConstraintAxis::Scale => "SCALE",
    }
}

pub(super) fn justify_from_wire(s: Option<&str>) -> Justify {
    match s {
        Some("CENTER") => Justify::Center,
        Some("MAX") => Justify::End,
        // Figma's `SPACE_EVENLY` is its "Auto" gap, which puts no space at the ends.
        Some("SPACE_BETWEEN" | "SPACE_EVENLY") => Justify::SpaceBetween,
        Some("SPACE_AROUND") => Justify::SpaceAround,
        Some("SPACE_EVENLY_CSS") => Justify::SpaceEvenly,
        _ => Justify::Start,
    }
}

pub(super) fn justify_to_wire(j: Justify) -> &'static str {
    match j {
        Justify::Start => "MIN",
        Justify::Center => "CENTER",
        Justify::End => "MAX",
        Justify::SpaceBetween => "SPACE_BETWEEN",
        Justify::SpaceAround => "SPACE_AROUND",
        Justify::SpaceEvenly => "SPACE_EVENLY_CSS",
    }
}

pub(super) fn align_from_wire(s: Option<&str>) -> Align {
    match s {
        Some("CENTER") => Align::Center,
        Some("MAX") => Align::End,
        Some("STRETCH") => Align::Stretch,
        Some("BASELINE") => Align::Baseline,
        _ => Align::Start,
    }
}

pub(super) fn align_self_from_wire(s: Option<&str>) -> Option<Align> {
    match s {
        Some("MIN") => Some(Align::Start),
        Some("CENTER") => Some(Align::Center),
        Some("MAX") => Some(Align::End),
        Some("STRETCH") => Some(Align::Stretch),
        Some("BASELINE") => Some(Align::Baseline),
        _ => None,
    }
}

fn grid_child_align_from_wire(s: Option<&str>) -> Option<Align> {
    match s {
        Some("MIN") => Some(Align::Start),
        Some("CENTER") => Some(Align::Center),
        Some("MAX") => Some(Align::End),
        _ => None,
    }
}

/// `None` for what a grid cell cannot do in Figma, where a child that fills its cell says so by its size.
fn grid_child_align_to_wire(align: Align) -> Option<&'static str> {
    match align {
        Align::Start => Some("MIN"),
        Align::Center => Some("CENTER"),
        Align::End => Some("MAX"),
        Align::Stretch | Align::SpaceBetween | Align::Baseline => None,
    }
}

/// Writes how `node` lies in its grid cell.
pub(super) fn emit_grid_child_align(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
) -> DesignResult<()> {
    let Some(placement) = node.grid_placement else {
        return Ok(());
    };
    for (field, attr, align) in [
        (
            "gridChildHorizontalAlign",
            "grid-align-x",
            placement.grid_child_horizontal_align,
        ),
        (
            "gridChildVerticalAlign",
            "grid-align-y",
            placement.grid_child_vertical_align,
        ),
    ] {
        let Some(align) = align else { continue };
        let wire = grid_child_align_to_wire(align).ok_or_else(|| {
            DesignError::Validation(format!(
                "node `{}`: `{attr}={align:?}` cannot be written to a .fig file; use start, center or end, or let the child fill its cell with `w=fill` or `h=fill`",
                node.id.as_str()
            ))
        })?;
        nc.insert(field.to_owned(), KiwiValue::enum_named(wire));
    }
    Ok(())
}

pub(super) fn align_to_stack_align_wire(a: Align) -> &'static str {
    // Figma encodes container cross-axis stretch as MIN plus stackChildAlignSelf = STRETCH on children.
    match a {
        Align::Start | Align::Stretch | Align::SpaceBetween => "MIN",
        Align::Center => "CENTER",
        Align::End => "MAX",
        Align::Baseline => "BASELINE",
    }
}

pub(super) fn align_to_child_align_self_wire(a: Align) -> &'static str {
    match a {
        Align::Start | Align::SpaceBetween => "MIN",
        Align::Center => "CENTER",
        Align::End => "MAX",
        Align::Stretch => "STRETCH",
        Align::Baseline => "BASELINE",
    }
}

pub(super) fn sizing_from_wire(s: Option<&str>) -> SizingMode {
    match s {
        Some("RESIZE_TO_FIT" | "RESIZE_TO_FIT_WITH_IMPLICIT_SIZE") => SizingMode::Hug,
        _ => SizingMode::Fixed,
    }
}

pub(super) fn sizing_to_wire(s: SizingMode) -> &'static str {
    match s {
        SizingMode::Hug => "RESIZE_TO_FIT_WITH_IMPLICIT_SIZE",
        SizingMode::Fixed | SizingMode::Fill => "FIXED",
    }
}

/// How a container lays out its children, without what only a wrapping or grid layout has.
pub(super) fn stack_fields(
    layout: &AutoLayout,
    horizontal: SizingMode,
    vertical: SizingMode,
) -> [(&'static str, KiwiValue); 10] {
    let (mode, primary, counter) = match layout.mode {
        LayoutMode::Horizontal => ("HORIZONTAL", horizontal, vertical),
        LayoutMode::Vertical => ("VERTICAL", vertical, horizontal),
        LayoutMode::Grid => ("GRID", SizingMode::Fixed, SizingMode::Fixed),
        LayoutMode::None => ("NONE", SizingMode::Fixed, SizingMode::Fixed),
    };
    let word = |word: &str| KiwiValue::enum_named(word);
    let number = KiwiValue::Float;
    [
        ("stackMode", word(mode)),
        ("stackSpacing", number(layout.gap)),
        ("stackVerticalPadding", number(layout.padding.top)),
        ("stackHorizontalPadding", number(layout.padding.left)),
        ("stackPaddingBottom", number(layout.padding.bottom)),
        ("stackPaddingRight", number(layout.padding.right)),
        ("stackPrimarySizing", word(sizing_to_wire(primary))),
        ("stackCounterSizing", word(sizing_to_wire(counter))),
        (
            "stackPrimaryAlignItems",
            word(justify_to_wire(layout.justify)),
        ),
        (
            "stackCounterAlignItems",
            word(align_to_stack_align_wire(layout.align_items)),
        ),
    ]
}

pub(super) fn extract_grid_track_guids(nc: &KiwiValue, field: &str) -> Vec<WireGuid> {
    let Some(entries) = nc
        .field(field)
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, WireGuid)> = entries
        .iter()
        .filter_map(|e| {
            let id = e.field("id").and_then(guid_from_kiwi)?;
            let pos = e
                .field("position")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            Some((pos, id))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, g)| g).collect()
}

pub(super) fn grid_track_from_sizing(track_size: &KiwiValue) -> GridTrack {
    let func = track_size
        .field("maxSizing")
        .or_else(|| track_size.field("minSizing"));
    let Some(func) = func else {
        return GridTrack::Auto;
    };
    let kind = func.field("type").and_then(KiwiValue::as_str);
    let val = func
        .field("value")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    match kind {
        Some("FIXED") => GridTrack::Fixed(val),
        Some("FLEX") if val > 0.0 => GridTrack::Fr(val),
        Some("HUG") => GridTrack::Hug,
        _ => GridTrack::Auto,
    }
}

pub(super) fn import_grid_tracks(
    nc: &KiwiValue,
    pos_field: &str,
    sizing_field: &str,
) -> Vec<GridTrack> {
    let ordered_guids = extract_grid_track_guids(nc, pos_field);
    let mut sizing_by_guid: BTreeMap<WireGuid, GridTrack> = BTreeMap::new();
    let mut fallback_tracks = Vec::new();
    if let Some(entries) = nc
        .field(sizing_field)
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let track = entry
                .field("trackSize")
                .map_or(GridTrack::Auto, grid_track_from_sizing);
            if let Some(id) = entry.field("id").and_then(guid_from_kiwi) {
                sizing_by_guid.insert(id, track);
            }
            fallback_tracks.push(track);
        }
    }
    if ordered_guids.is_empty() {
        return fallback_tracks;
    }
    ordered_guids
        .into_iter()
        .map(|g| sizing_by_guid.get(&g).copied().unwrap_or(GridTrack::Auto))
        .collect()
}

pub(super) fn grid_sizing_func_to_kiwi(kind: &str, value: f32) -> KiwiValue {
    let mut m = BTreeMap::new();
    m.insert("type".to_owned(), KiwiValue::enum_named(kind));
    m.insert("value".to_owned(), KiwiValue::Float(value));
    KiwiValue::Object(m)
}

pub(super) fn build_grid_tracks_kiwi(
    tracks: &[GridTrack],
    prefix: &str,
    node_id: &NodeId,
    existing_guids: &[WireGuid],
    alloc: &mut GuidAllocator,
) -> (Vec<WireGuid>, KiwiValue, KiwiValue) {
    let mut guids = Vec::with_capacity(tracks.len());
    let mut pos_entries = Vec::with_capacity(tracks.len());
    let mut sizing_entries = Vec::new();

    for (idx, &track) in tracks.iter().enumerate() {
        let g = if let Some(&existing) = existing_guids.get(idx) {
            alloc.reserve(existing);
            existing
        } else {
            alloc.alloc_deterministic(&format!("{prefix}:{}:{idx}", node_id.as_str()), 4)
        };
        guids.push(g);
        let mut pe = BTreeMap::new();
        pe.insert("id".to_owned(), guid_to_kiwi(g));
        pe.insert(
            "position".to_owned(),
            KiwiValue::String(fractional_position(idx)),
        );
        pos_entries.push(KiwiValue::Object(pe));

        let sizing_fn = match track {
            GridTrack::Fixed(px) => Some(("FIXED", px)),
            GridTrack::Fr(v) => Some(("FLEX", v)),
            GridTrack::Hug => Some(("HUG", 0.0)),
            GridTrack::Auto => None,
        };
        if let Some((kind, val)) = sizing_fn {
            let mut ts = BTreeMap::new();
            ts.insert("minSizing".to_owned(), grid_sizing_func_to_kiwi(kind, val));
            ts.insert("maxSizing".to_owned(), grid_sizing_func_to_kiwi(kind, val));
            let mut se = BTreeMap::new();
            se.insert("id".to_owned(), guid_to_kiwi(g));
            se.insert("trackSize".to_owned(), KiwiValue::Object(ts));
            sizing_entries.push(KiwiValue::Object(se));
        }
    }

    let mut pos_map = BTreeMap::new();
    pos_map.insert("entries".to_owned(), KiwiValue::Array(pos_entries));
    let mut sizing_map = BTreeMap::new();
    sizing_map.insert("entries".to_owned(), KiwiValue::Array(sizing_entries));
    (
        guids,
        KiwiValue::Object(pos_map),
        KiwiValue::Object(sizing_map),
    )
}

pub(super) fn reconcile_grid_anchors_on_nc(
    nc: &mut KiwiValue,
    node: &NodeRecord,
    parent_node_id: Option<&NodeId>,
    grid_col_track_guids: &BTreeMap<NodeId, Vec<WireGuid>>,
    grid_row_track_guids: &BTreeMap<NodeId, Vec<WireGuid>>,
    old_parent_col_guids: &[WireGuid],
    old_parent_row_guids: &[WireGuid],
) {
    let Some(parent_id) = parent_node_id else {
        return;
    };
    let Some(map) = (match nc {
        KiwiValue::Object(m) => Some(m),
        _ => None,
    }) else {
        return;
    };

    if let Some(row_guids) = grid_row_track_guids.get(parent_id) {
        let desired_row = node.grid_placement.and_then(|gp| gp.row).or_else(|| {
            let old_anchor = map.get("gridRowAnchor").and_then(guid_from_kiwi)?;
            old_parent_row_guids
                .iter()
                .position(|&g| g == old_anchor)
                .map(|i| (i + 1) as u32)
        });
        if let Some(row_line) = desired_row
            && row_line >= 1
        {
            if let Some(&target_guid) = row_guids.get((row_line - 1) as usize) {
                map.insert("gridRowAnchor".to_owned(), guid_to_kiwi(target_guid));
            } else {
                map.remove("gridRowAnchor");
            }
        } else if let Some(cur_anchor) = map.get("gridRowAnchor").and_then(guid_from_kiwi)
            && !row_guids.contains(&cur_anchor)
        {
            map.remove("gridRowAnchor");
        }
    }

    if let Some(col_guids) = grid_col_track_guids.get(parent_id) {
        let desired_col = node.grid_placement.and_then(|gp| gp.col).or_else(|| {
            let old_anchor = map.get("gridColumnAnchor").and_then(guid_from_kiwi)?;
            old_parent_col_guids
                .iter()
                .position(|&g| g == old_anchor)
                .map(|i| (i + 1) as u32)
        });
        if let Some(col_line) = desired_col
            && col_line >= 1
        {
            if let Some(&target_guid) = col_guids.get((col_line - 1) as usize) {
                map.insert("gridColumnAnchor".to_owned(), guid_to_kiwi(target_guid));
            } else {
                map.remove("gridColumnAnchor");
            }
        } else if let Some(cur_anchor) = map.get("gridColumnAnchor").and_then(guid_from_kiwi)
            && !col_guids.contains(&cur_anchor)
        {
            map.remove("gridColumnAnchor");
        }
    }
}

pub(super) struct ImportedNodeLayout {
    pub(super) auto_layout: Option<AutoLayout>,
    pub(super) layout_sizing_h: SizingMode,
    pub(super) layout_sizing_v: SizingMode,
    pub(super) layout_grow: f32,
    pub(super) align_self: Option<Align>,
    pub(super) layout_positioning_absolute: bool,
    pub(super) min_width: Option<f32>,
    pub(super) max_width: Option<f32>,
    pub(super) min_height: Option<f32>,
    pub(super) max_height: Option<f32>,
    pub(super) grid_placement: Option<GridPlacement>,
}

pub(super) fn import_node_layout_and_grid(
    nc: &KiwiValue,
    stack_mode_str: Option<&str>,
    parent_guid: Option<WireGuid>,
    parent_stack_mode: Option<&str>,
    grid_parent_row_index: &BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    grid_parent_col_index: &BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
) -> ImportedNodeLayout {
    let layout_mode = match stack_mode_str {
        Some("HORIZONTAL") => LayoutMode::Horizontal,
        Some("VERTICAL") => LayoutMode::Vertical,
        Some("GRID") => LayoutMode::Grid,
        _ => LayoutMode::None,
    };
    let (auto_layout, mut layout_sizing_h, mut layout_sizing_v) = if layout_mode != LayoutMode::None
    {
        let base_pad = nc
            .field("stackPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let top = nc
            .field("stackVerticalPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);
        let left = nc
            .field("stackHorizontalPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);
        let bottom = nc
            .field("stackPaddingBottom")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);
        let right = nc
            .field("stackPaddingRight")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);

        let primary_sizing = if nc.field("stackPrimarySizing").is_none()
            && matches!(layout_mode, LayoutMode::Horizontal | LayoutMode::Vertical)
        {
            SizingMode::Hug
        } else {
            sizing_from_wire(nc.field("stackPrimarySizing").and_then(KiwiValue::as_str))
        };
        let counter_sizing =
            sizing_from_wire(nc.field("stackCounterSizing").and_then(KiwiValue::as_str));
        let (sh, sv) = match layout_mode {
            LayoutMode::Horizontal => (primary_sizing, counter_sizing),
            LayoutMode::Vertical => (counter_sizing, primary_sizing),
            LayoutMode::Grid | LayoutMode::None => (SizingMode::Fixed, SizingMode::Fixed),
        };

        let base_gap = if layout_mode == LayoutMode::Grid {
            nc.field("gridColumnGap")
                .or_else(|| nc.field("stackSpacing"))
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        } else {
            nc.field("stackSpacing")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let mut counter_axis_spacing = nc
            .field("stackCounterSpacing")
            .and_then(KiwiValue::as_f32)
            .and_then(|v| v.is_finite().then_some(v));
        if layout_mode == LayoutMode::Grid
            && counter_axis_spacing.is_none()
            && let Some(rg) = nc
                .field("gridRowGap")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
            && (rg - base_gap).abs() > 1e-5
        {
            counter_axis_spacing = Some(rg);
        }
        let align_content = match nc
            .field("stackCounterAlignContent")
            .and_then(KiwiValue::as_str)
        {
            Some("STRETCH") => Some(Align::Stretch),
            Some("SPACE_BETWEEN") => Some(Align::SpaceBetween),
            _ => None,
        };
        let (grid_columns, grid_rows) = if layout_mode == LayoutMode::Grid {
            (
                import_grid_tracks(nc, "gridColumns", "gridColumnsSizing"),
                import_grid_tracks(nc, "gridRows", "gridRowsSizing"),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let al = AutoLayout {
            mode: layout_mode,
            wrap: nc.field("stackWrap").and_then(KiwiValue::as_str) == Some("WRAP"),
            justify: justify_from_wire(
                nc.field("stackPrimaryAlignItems")
                    .or_else(|| nc.field("stackJustify"))
                    .and_then(KiwiValue::as_str),
            ),
            align_items: align_from_wire(
                nc.field("stackCounterAlignItems")
                    .or_else(|| nc.field("stackCounterAlign"))
                    .and_then(KiwiValue::as_str),
            ),
            align_content,
            gap: base_gap,
            counter_axis_spacing,
            padding: Padding {
                top,
                right,
                bottom,
                left,
            },
            reverse_z_index: nc
                .field("stackReverseZIndex")
                .and_then(KiwiValue::as_bool)
                .unwrap_or(false),
            strokes_included_in_layout: nc
                .field("bordersTakeSpace")
                .and_then(KiwiValue::as_bool)
                .unwrap_or(false),
            grid_columns,
            grid_rows,
        };
        (Some(al), sh, sv)
    } else {
        (None, SizingMode::Fixed, SizingMode::Fixed)
    };

    let layout_grow = nc
        .field("stackChildPrimaryGrow")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let align_self =
        align_self_from_wire(nc.field("stackChildAlignSelf").and_then(KiwiValue::as_str));
    let layout_positioning_absolute =
        nc.field("stackPositioning").and_then(KiwiValue::as_str) == Some("ABSOLUTE");

    match parent_stack_mode {
        Some("HORIZONTAL") if layout_grow > 0.0 && layout_sizing_h == SizingMode::Fixed => {
            layout_sizing_h = SizingMode::Fill;
        }
        Some("VERTICAL") if layout_grow > 0.0 && layout_sizing_v == SizingMode::Fixed => {
            layout_sizing_v = SizingMode::Fill;
        }
        _ => {}
    }

    let min_width = nc
        .field("minSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("x"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v > 0.0);
    let min_height = nc
        .field("minSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("y"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v > 0.0);
    let max_width = nc
        .field("maxSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("x"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let max_height = nc
        .field("maxSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("y"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v >= 0.0);

    let grid_row_anchor = nc
        .field("gridRowAnchor")
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g))
        .and_then(|anchor| {
            let pg = parent_guid?;
            grid_parent_row_index.get(&pg)?.get(&anchor).copied()
        });
    let grid_col_anchor = nc
        .field("gridColumnAnchor")
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g))
        .and_then(|anchor| {
            let pg = parent_guid?;
            grid_parent_col_index.get(&pg)?.get(&anchor).copied()
        });
    // Figma leaves stale alignment on nodes moved out of a grid.
    let grid_child_align = |field: &str| {
        if parent_stack_mode != Some("GRID") {
            return None;
        }
        grid_child_align_from_wire(nc.field(field).and_then(KiwiValue::as_str))
    };
    let grid_child_horizontal_align = grid_child_align("gridChildHorizontalAlign");
    let grid_child_vertical_align = grid_child_align("gridChildVerticalAlign");
    let grid_placement = if grid_row_anchor.is_some()
        || grid_col_anchor.is_some()
        || nc.field("gridRowSpan").is_some()
        || nc.field("gridColumnSpan").is_some()
        || grid_child_horizontal_align.is_some()
        || grid_child_vertical_align.is_some()
    {
        Some(GridPlacement {
            row: grid_row_anchor,
            col: grid_col_anchor,
            row_span: nc
                .field("gridRowSpan")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(1),
            col_span: nc
                .field("gridColumnSpan")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(1),
            grid_child_horizontal_align,
            grid_child_vertical_align,
        })
    } else {
        None
    };

    ImportedNodeLayout {
        auto_layout,
        layout_sizing_h,
        layout_sizing_v,
        layout_grow,
        align_self,
        layout_positioning_absolute,
        min_width,
        max_width,
        min_height,
        max_height,
        grid_placement,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import_grid_placement(
        fields: &[(&str, KiwiValue)],
        parent_stack_mode: Option<&str>,
    ) -> Option<GridPlacement> {
        let nc = KiwiValue::Object(
            fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        );
        let no_tracks = BTreeMap::new();
        import_node_layout_and_grid(&nc, None, None, parent_stack_mode, &no_tracks, &no_tracks)
            .grid_placement
    }

    #[test]
    fn justify_wire_names_map_in_both_directions() {
        for (wire, justify) in [
            ("MIN", Justify::Start),
            ("CENTER", Justify::Center),
            ("MAX", Justify::End),
            ("SPACE_BETWEEN", Justify::SpaceBetween),
            ("SPACE_AROUND", Justify::SpaceAround),
            ("SPACE_EVENLY_CSS", Justify::SpaceEvenly),
        ] {
            assert_eq!(justify_from_wire(Some(wire)), justify, "{wire}");
            assert_eq!(justify_to_wire(justify), wire);
        }
        assert_eq!(
            justify_from_wire(Some("SPACE_EVENLY")),
            Justify::SpaceBetween
        );
        assert_eq!(justify_from_wire(None), Justify::Start);
    }

    #[test]
    fn grid_child_align_is_imported_only_under_a_grid_parent() {
        let (h, v) = ("gridChildHorizontalAlign", "gridChildVerticalAlign");
        for (wire, align) in [
            ("MIN", Align::Start),
            ("CENTER", Align::Center),
            ("MAX", Align::End),
        ] {
            let value = KiwiValue::enum_named(wire);
            assert_eq!(
                import_grid_placement(&[(h, value.clone())], Some("GRID")),
                Some(GridPlacement {
                    grid_child_horizontal_align: Some(align),
                    ..GridPlacement::default()
                })
            );
            assert_eq!(
                import_grid_placement(&[(v, value.clone())], Some("GRID")),
                Some(GridPlacement {
                    grid_child_vertical_align: Some(align),
                    ..GridPlacement::default()
                })
            );
            for parent in [None, Some("NONE"), Some("HORIZONTAL")] {
                let stale = [(h, value.clone()), (v, value.clone())];
                assert_eq!(import_grid_placement(&stale, parent), None);
            }
        }
        let auto = KiwiValue::enum_named("AUTO");
        let auto_fields = [(h, auto.clone()), (v, auto)];
        assert_eq!(import_grid_placement(&auto_fields, Some("GRID")), None);
        assert_eq!(import_grid_placement(&[], Some("GRID")), None);
    }
}
