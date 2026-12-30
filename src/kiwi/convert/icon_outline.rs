//! The outline of a bundled icon in a `.fig`.
//!
//! Figma knows no icons, so a file has to hold the shape. Our plugin data keeps the name and the digest of the
//! network that we wrote: as long as the two agree the layer is still that icon, and otherwise a vector.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use tiny_skia::{Path, PathBuilder};

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::{NodeKind, NodeRecord};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::RequestMemoryBudget;
use crate::text_icons::LucideIconResolver;
use crate::traits::IconResolver;

use super::blob_table::{BlobBytesLookup, rows_of};
use super::path_encode::encode_vector_network_blob;

/// Curves of an outline stay within a quarter of the usual tolerance, because icons get scaled up.
const STROKE_RESOLUTION: f32 = 4.0;

/// The areas that an icon covers, in the units of its own drawing.
pub(super) struct IconOutline {
    pub(super) size: (f32, f32),
    /// Areas with their winding rules. All strokes are one of them, so that crossing lines do not add up.
    pub(super) areas: Vec<(Path, &'static str)>,
    pub(super) network: Vec<u8>,
    pub(super) network_digest: String,
}

/// The outline of the icon that `node` shows; `None` for other nodes and for names that are not bundled.
pub(super) fn of_node(
    node: &NodeRecord,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Arc<IconOutline>>> {
    // Holds at most one entry for each bundled icon.
    static OUTLINES: Mutex<BTreeMap<&'static str, Arc<IconOutline>>> = Mutex::new(BTreeMap::new());

    let name = node.icon_name.as_deref();
    let Some(svg) = name
        .filter(|_| node.kind == NodeKind::Icon)
        .and_then(|name| LucideIconResolver.resolve_svg(name))
    else {
        return Ok(None);
    };
    let mut outlines = OUTLINES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = outlines.get(svg) {
        return Ok(Some(Arc::clone(known)));
    }
    let Some(outline) = outline_svg(svg, budget)? else {
        return Ok(None);
    };
    let outline = Arc::new(outline);
    outlines.insert(svg, Arc::clone(&outline));
    Ok(Some(outline))
}

/// Whether the record `nc` still has the network with the digest `written`, and nothing drawn besides.
pub(super) fn is_as_written(
    nc: &KiwiValue,
    written: &str,
    blobs: BlobBytesLookup<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<bool> {
    let network = nc
        .field("vectorData")
        .and_then(|data| data.field("vectorNetworkBlob"))
        .and_then(KiwiValue::as_u32)
        .filter(|_| rows_of(Some(nc), "strokeGeometry").is_empty());
    let Some(network) = network else {
        return Ok(false);
    };
    let stored = blobs.get_payload(network, budget)?;
    Ok(stored.is_some_and(|(bytes, _res)| sha256_hex(&bytes) == written))
}

fn outline_svg(svg: &str, budget: &RequestMemoryBudget) -> DesignResult<Option<IconOutline>> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default())
        .map_err(|err| DesignError::Codec(format!("a bundled icon is not readable: {err}")))?;
    let mut strokes = PathBuilder::new();
    let mut areas = Vec::new();
    collect_areas(tree.root(), &mut strokes, &mut areas);
    areas.extend(strokes.finish().map(|path| (path, "NONZERO")));

    let contours: Vec<(&Path, &str)> = areas.iter().map(|(path, rule)| (path, *rule)).collect();
    let Some(network) = encode_vector_network_blob(&contours, &[], budget)? else {
        return Ok(None);
    };
    Ok(Some(IconOutline {
        size: (tree.size().width(), tree.size().height()),
        network_digest: sha256_hex(&network),
        areas,
        network,
    }))
}

fn collect_areas(
    group: &usvg::Group,
    strokes: &mut PathBuilder,
    fills: &mut Vec<(Path, &'static str)>,
) {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_areas(child, strokes, fills),
            usvg::Node::Path(path) if path.is_visible() => {
                let placed = |outline: Path| outline.transform(path.abs_transform());
                if let Some(fill) = path.fill() {
                    let rule = match fill.rule() {
                        usvg::FillRule::NonZero => "NONZERO",
                        usvg::FillRule::EvenOdd => "ODD",
                    };
                    fills.extend(placed(path.data().clone()).map(|area| (area, rule)));
                }
                let stroked = path.stroke().and_then(|stroke| {
                    path.data()
                        .stroke(&stroke.to_tiny_skia(), STROKE_RESOLUTION)
                });
                if let Some(area) = stroked.and_then(placed) {
                    strokes.push_path(&area);
                }
            }
            _ => {}
        }
    }
}
