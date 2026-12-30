//! What an older import left out of a project, and only another import brings back.

use std::collections::{BTreeMap, BTreeSet};

use crate::assets::collect_asset_references;
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, NodeKind, NodeRecord, PreservedFigData,
    WireGuid,
};
use crate::kiwi::decode_binary_schema_with_limits;
use crate::kiwi::schema_table::{KiwiValue, try_default_fig_schema};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::blob_table::rows_of;
use super::utf::guid_from_kiwi;

const STYLE_KEY: &str = "style:";

/// The names of the image and of the reduced image of every image paint of the nodeChange `nc` and of its override rows.
pub(super) fn thumbnail_names(nc: &KiwiValue) -> impl Iterator<Item = (String, String)> {
    let hash_of = |paint: &KiwiValue, field: &str| {
        let hash = paint.field(field)?.field("hash")?.as_bytes()?;
        (!hash.is_empty()).then(|| hex::encode(hash))
    };
    let rows = rows_of(nc.field("symbolData"), "symbolOverrides");
    std::iter::once(nc)
        .chain(rows)
        .flat_map(|owner| {
            let lists = ["fillPaints", "strokePaints"].into_iter();
            lists.flat_map(move |list| rows_of(Some(owner), list))
        })
        .filter_map(move |paint| {
            Some((hash_of(paint, "image")?, hash_of(paint, "imageThumbnail")?))
        })
}

/// The records of the layers and styles that show an image, each with the layer.
fn image_records(doc: &AkDesignDocument) -> BTreeMap<WireGuid, Option<&str>> {
    let Some(preserved) = &doc.preserved else {
        return BTreeMap::new();
    };
    let mut records = BTreeMap::new();
    for reference in collect_asset_references(doc) {
        if let Some((id, node)) = reference
            .node_id
            .and_then(|id| doc.nodes.get_key_value(&id))
        {
            let guid = node
                .wire_guid
                .or_else(|| preserved.source_to_wire.get(id).copied());
            records.extend(guid.map(|guid| (guid, Some(id.as_str()))));
        } else if let Some(style) = reference.location.strip_prefix("style.")
            && let Some((style, _)) = style.rsplit_once(".paints[")
            && let Some(guid) = preserved.resource_guids.get(&format!("{STYLE_KEY}{style}"))
        {
            records.entry(*guid).or_insert(None);
        }
    }
    records
}

/// Calls `visit` with the stored record of each of `guids`.
pub(super) fn read_records<T>(
    preserved: &PreservedFigData,
    guids: impl IntoIterator<Item = (WireGuid, T)>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    mut visit: impl FnMut(T, &KiwiValue),
) -> DesignResult<()> {
    let owned = (!preserved.schema_blob.is_empty())
        .then(|| decode_binary_schema_with_limits(&preserved.schema_blob, budget, limits))
        .transpose()?;
    let schema = match &owned {
        Some((schema, _)) => schema,
        None => try_default_fig_schema()?,
    };
    let store = &preserved.wire_store;
    let reader = WireStoreReader::open(schema, store, budget, limits)?;
    for (guid, item) in guids {
        let record = reader.decode_primary_node_change(schema, store, guid, budget, limits)?;
        if let Some((nc, _reservation)) = record {
            visit(item, &nc);
        }
    }
    Ok(())
}

/// Says so if the `.fig` file held reduced images that `assets`, which has all that `doc` names, does not.
pub(crate) fn lost_thumbnails(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<CapabilityDiagnostic>> {
    let Some(preserved) = &doc.preserved else {
        return Ok(None);
    };
    // The envelope lists every image of the file, so a file that never had a reduced image is not blamed.
    let held = &preserved.asset_wire_to_sha256;
    let is_held = |sha256: &String| assets.contains(&sha256.to_ascii_lowercase());
    if preserved.wire_store.is_empty() || held.values().all(is_held) {
        return Ok(None);
    }
    let records = image_records(doc);
    if records.is_empty() {
        return Ok(None);
    }
    let (mut lost, mut first) = (BTreeSet::new(), None);
    read_records(preserved, records, budget, limits, |layer, nc| {
        for (image, thumbnail) in thumbnail_names(nc) {
            let has_image = held.get(&image).is_some_and(is_held);
            if has_image && held.get(&thumbnail).is_some_and(|sha256| !is_held(sha256)) {
                first = first.or(layer);
                lost.insert(thumbnail);
            }
        }
    })?;
    Ok((!lost.is_empty()).then(|| CapabilityDiagnostic {
        code: "ReducedImagesNotImported".to_owned(),
        node_id: first.map(str::to_owned),
        message: format!(
            "an older version imported this project without {} reduced image(s) that the .fig file holds beside large ones: a built file lacks them, and small images are drawn from the large one; import the .fig file again",
            lost.len()
        ),
    }))
}

/// Says so if components stood inside other layers and the project has them at the top of their page.
///
/// The texts without a level are those of the version that forgot the place of a component with a file of its own.
pub(crate) fn moved_components(
    doc: &AkDesignDocument,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<CapabilityDiagnostic>> {
    let unlevelled = doc.preserved.as_ref().filter(|p| p.text_level == 0);
    let Some(preserved) = unlevelled.filter(|p| !p.wire_store.is_empty()) else {
        return Ok(None);
    };
    let ids = &preserved.source_to_wire;
    let guid_of = |node: &NodeRecord| node.wire_guid.or_else(|| ids.get(&node.id).copied());
    let layers: BTreeSet<WireGuid> = doc.nodes.values().filter_map(guid_of).collect();
    let on_page = doc.nodes.values().filter(|node| {
        node.parent.is_none() && matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
    });
    let on_page = on_page.filter_map(|node| Some((guid_of(node)?, node.id.as_str())));
    let (mut count, mut first) = (0, None);
    read_records(preserved, on_page, budget, limits, |id, nc| {
        let parent = nc
            .field("parentIndex")
            .and_then(|index| index.field("guid"));
        if parent
            .and_then(guid_from_kiwi)
            .is_some_and(|parent| layers.contains(&parent))
        {
            first = first.or(Some(id));
            count += 1;
        }
    })?;
    Ok(first.map(|first| CapabilityDiagnostic {
        code: "NestedComponentsMoved".to_owned(),
        node_id: Some(first.to_owned()),
        message: format!(
            "an older version imported this project and moved {count} component(s) out of the layers that hold them in the .fig file, to the top of their page; import the .fig file again"
        ),
    }))
}
