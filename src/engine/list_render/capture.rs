//! Encodes a frame while it is drawn.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::assets::normalize_asset_hash;
use crate::engine::cache::deps::Dependency;
use crate::engine::cache::list_entry::{EntryHead, FrameEntry, MAX_LIST_ENTRY_BYTES};
use crate::ir::{
    AssetStore, CapabilityDiagnostic, CompiledFigArtifact, NodeCrumb, NodeId,
    ResolvedRenderBackend, SourceSpan,
};
use crate::kiwi::convert::StoredImage;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::codec::{Writer, encode_list, encode_nodes};
use crate::raster::display_list::{DisplayList, NodeNotes};
use crate::raster::frame::{FrameHead, FrameTap};
use crate::text_icons::emoji::installed_emoji_fingerprint;

pub(super) struct CapturedFrame {
    frame: FrameHead,
    halo_pad: u32,
    outside: Vec<NodeCrumb>,
    list_bytes: Vec<u8>,
    nodes_bytes: Vec<u8>,
    _encode_reservation: MemoryReservation,
    images: Vec<StoredImage>,
    emoji_fonts: Option<String>,
}

impl CapturedFrame {
    pub(super) fn assemble(
        self,
        key: [u8; 32],
        container: String,
        dependencies: Vec<Dependency>,
        drawn_by: ResolvedRenderBackend,
        artifact: CompiledFigArtifact,
        load_diagnostics: Vec<CapabilityDiagnostic>,
        metadata: &RequestMemoryBudget,
    ) -> Result<FrameEntry, String> {
        let head = EntryHead {
            key,
            dependencies,
            container,
            images: self.images,
            emoji_fonts: self.emoji_fonts,
            frame: self.frame,
            halo_pad: self.halo_pad,
            drawn_by,
            outside: self.outside,
            artifact,
            load_diagnostics,
        };
        FrameEntry::assemble(head, &self.list_bytes, &self.nodes_bytes, metadata)
            .map_err(|err| err.to_string())
    }
}

pub(super) struct EntryTap<'a> {
    pub(super) sources: Option<&'a BTreeMap<NodeId, SourceSpan>>,
    pub(super) metadata: RequestMemoryBudget,
    pub(super) assets: &'a AssetStore,
    pub(super) captured: Option<Result<CapturedFrame, String>>,
}

impl FrameTap for EntryTap<'_> {
    fn notes(&self) -> NodeNotes<'_> {
        NodeNotes::Details {
            sources: self.sources,
        }
    }

    fn metadata(&self) -> &RequestMemoryBudget {
        &self.metadata
    }

    fn recorded(
        &mut self,
        frame: FrameHead,
        list: &DisplayList,
        halo_pad: u32,
        outside: Vec<NodeCrumb>,
    ) {
        self.captured = Some((|| {
            let mut list_bytes = Vec::new();
            let image_names = encode_list(
                list,
                &mut Writer::new(&mut list_bytes, MAX_LIST_ENTRY_BYTES),
            )
            .map_err(|err| err.to_string())?;
            let mut nodes_bytes = Vec::new();
            let remaining = MAX_LIST_ENTRY_BYTES.saturating_sub(list_bytes.len());
            encode_nodes(list, &mut Writer::new(&mut nodes_bytes, remaining))
                .map_err(|err| err.to_string())?;
            let encode_reservation = self
                .metadata
                .try_reserve(list_bytes.len().saturating_add(nodes_bytes.len()))
                .map_err(|err| err.to_string())?;
            let images = collect_stored_images(self.assets, image_names)?;
            let emoji_fonts = if list.uses_emoji_fonts() {
                Some(installed_emoji_fingerprint().map_err(|err| err.to_string())?)
            } else {
                None
            };
            Ok(CapturedFrame {
                frame,
                halo_pad,
                outside,
                list_bytes,
                nodes_bytes,
                _encode_reservation: encode_reservation,
                images,
                emoji_fonts,
            })
        })());
    }
}

fn collect_stored_images(
    assets: &AssetStore,
    image_names: BTreeSet<String>,
) -> Result<Vec<StoredImage>, String> {
    let mut pending: VecDeque<String> = image_names.into_iter().collect();
    let mut rows: BTreeMap<String, StoredImage> = BTreeMap::new();
    while let Some(raw_key) = pending.pop_front() {
        let key = if assets.contains(&raw_key) || assets.thumbnail_of(&raw_key).is_some() {
            raw_key
        } else if let Some(norm) = normalize_asset_hash(&raw_key)
            && (assets.contains(&norm) || assets.thumbnail_of(&norm).is_some())
        {
            norm
        } else {
            raw_key
        };
        if rows.contains_key(&key) {
            continue;
        }
        let thumbnail = assets.thumbnail_of(&key).map(str::to_owned);
        if let Some(thumb) = &thumbnail {
            pending.push_back(thumb.clone());
        }
        if assets.blobs.contains_key(&key) {
            return Err(format!("in-memory image blob `{key}` has no archive entry"));
        }
        let entry = match assets.lazy_sources.get(&key) {
            Some(source) => match source.archive_entry() {
                Ok(Some(archive)) => Some(archive),
                Ok(None) => return Err(format!("image `{key}` comes from a non-archive source")),
                Err(err) => return Err(format!("failed to read archive entry for `{key}`: {err}")),
            },
            None => None,
        };
        rows.insert(
            key.clone(),
            StoredImage {
                key,
                entry,
                thumbnail,
            },
        );
    }
    Ok(rows.into_values().collect())
}
