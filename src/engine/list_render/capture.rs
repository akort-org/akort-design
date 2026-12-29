//! Encodes a frame while it is drawn.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::PathBuf;

use crate::assets::normalize_asset_hash;
use crate::engine::cache::deps::Dependency;
use crate::engine::cache::list_entry::{
    EntryBuildError, EntryHead, FrameEntry, MAX_LIST_ENTRY_BYTES,
};
use crate::error::DesignError;
use crate::ir::{
    AssetStore, CapabilityDiagnostic, CompiledFigArtifact, EmojiSource, NodeCrumb, NodeId,
    ResolvedRenderBackend, SourceSpan,
};
use crate::kiwi::convert::StoredImage;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::codec::{ListEncodeError, Writer, encode_list, encode_nodes};
use crate::raster::display_list::{DisplayList, NodeNotes};
use crate::raster::frame::{FrameHead, FrameTap};
use crate::text_icons::emoji::emoji_fingerprint;

#[derive(Debug)]
pub(in crate::engine) enum EntryCaptureError {
    NotRecorded,
    NotCaptured,
    Encode(ListEncodeError),
    Build(EntryBuildError),
    MetadataLimit(DesignError),
    InMemoryImageBlob { key: String },
    NonArchiveImageSource { key: String },
    ImageArchiveEntryRead { key: String, source: DesignError },
    EmojiFingerprint(DesignError),
}

impl fmt::Display for EntryCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRecorded => f.write_str("display list was not recorded for cache capture"),
            Self::NotCaptured => f.write_str("display list was not captured"),
            Self::Encode(err) => write!(f, "{err}"),
            Self::Build(err) => write!(f, "{err}"),
            Self::MetadataLimit(err) => write!(f, "{err}"),
            Self::InMemoryImageBlob { key } => {
                write!(f, "in-memory image blob `{key}` has no archive entry")
            }
            Self::NonArchiveImageSource { key } => {
                write!(f, "image `{key}` comes from a non-archive source")
            }
            Self::ImageArchiveEntryRead { key, source } => {
                write!(f, "failed to read archive entry for `{key}`: {source}")
            }
            Self::EmojiFingerprint(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EntryCaptureError {}

pub(super) struct EntryMeta<'a> {
    pub(super) key: [u8; 32],
    pub(super) container: String,
    pub(super) dependencies: Vec<Dependency>,
    pub(super) drawn_by: ResolvedRenderBackend,
    pub(super) artifact: CompiledFigArtifact,
    pub(super) load_diagnostics: Vec<CapabilityDiagnostic>,
    pub(super) metadata: &'a RequestMemoryBudget,
}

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
    pub(super) fn assemble(self, meta: EntryMeta<'_>) -> Result<FrameEntry, EntryCaptureError> {
        let head = EntryHead {
            key: meta.key,
            dependencies: meta.dependencies,
            container: meta.container,
            images: self.images,
            emoji_fonts: self.emoji_fonts,
            frame: self.frame,
            halo_pad: self.halo_pad,
            drawn_by: meta.drawn_by,
            outside: self.outside,
            artifact: meta.artifact,
            load_diagnostics: meta.load_diagnostics,
        };
        FrameEntry::assemble(head, &self.list_bytes, &self.nodes_bytes, meta.metadata)
            .map_err(EntryCaptureError::Build)
    }
}

pub(super) struct EntryTap<'a> {
    pub(super) sources: Option<&'a BTreeMap<NodeId, SourceSpan>>,
    pub(super) metadata: RequestMemoryBudget,
    pub(super) assets: &'a AssetStore,
    pub(super) collect_images: bool,
    pub(super) emoji: &'a EmojiSource,
    pub(super) font_dirs: &'a [PathBuf],
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) captured: Option<Result<CapturedFrame, EntryCaptureError>>,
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
            .map_err(EntryCaptureError::Encode)?;
            let mut nodes_bytes = Vec::new();
            let remaining = MAX_LIST_ENTRY_BYTES.saturating_sub(list_bytes.len());
            encode_nodes(list, &mut Writer::new(&mut nodes_bytes, remaining))
                .map_err(EntryCaptureError::Encode)?;
            let encode_reservation = self
                .metadata
                .try_reserve(list_bytes.len().saturating_add(nodes_bytes.len()))
                .map_err(EntryCaptureError::MetadataLimit)?;
            let (images, emoji_fonts) = if self.collect_images {
                let images = collect_stored_images(self.assets, image_names)?;
                let emoji_fonts = if list.uses_emoji_fonts() {
                    Some(
                        emoji_fingerprint(self.emoji, self.font_dirs, self.budget)
                            .map_err(EntryCaptureError::EmojiFingerprint)?,
                    )
                } else {
                    None
                };
                (images, emoji_fonts)
            } else {
                (Vec::new(), None)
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
) -> Result<Vec<StoredImage>, EntryCaptureError> {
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
            return Err(EntryCaptureError::InMemoryImageBlob { key });
        }
        let entry = match assets.lazy_sources.get(&key) {
            Some(source) => match source.archive_entry() {
                Ok(Some(archive)) => Some(archive),
                Ok(None) => return Err(EntryCaptureError::NonArchiveImageSource { key }),
                Err(source) => {
                    return Err(EntryCaptureError::ImageArchiveEntryRead { key, source });
                }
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
