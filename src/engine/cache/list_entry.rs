//! One entry of the display-list cache.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;

use sha2::{Digest as _, Sha256};

use crate::engine::cache::deps::{Dependency, DependencyState};
use crate::error::DesignError;
use crate::ir::{
    ArchiveEntry, CapabilityDiagnostic, ColorRgba, CompiledFigArtifact, NodeCrumb, NodeId,
    NodeKind, OccurrenceId, ResolvedRenderBackend,
};
use crate::kiwi::convert::{MAX_VERIFIED_IMAGE_BYTES, StoredImage};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::DisplayList;
use crate::raster::display_list::codec::{
    DL_CACHE_FORMAT_VERSION, ListDecodeError, ListEncodeError, Reader, Writer, decode_list,
    decode_nodes,
};
#[cfg(test)]
use crate::raster::display_list::codec::{encode_list, encode_nodes};
use crate::raster::frame::FrameHead;

pub(crate) const ENTRY_MAGIC: &[u8; 8] = b"AKORTDL\0";
pub(crate) const MAX_LIST_ENTRY_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const HEADER_BYTES: usize = 8 + 4 + 4 + 4 + 4;
pub(crate) const CHECKSUM_BYTES: usize = 32;

const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;

/// Metadata stored in the head section of a cached display-list entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EntryHead {
    pub(crate) key: [u8; 32],
    pub(crate) dependencies: Vec<Dependency>,
    /// The dependency that holds the images: the source or the compiled `.fig`.
    pub(crate) container: String,
    pub(crate) images: Vec<StoredImage>,
    pub(crate) emoji_fonts: Option<String>,
    pub(crate) frame: FrameHead,
    pub(crate) halo_pad: u32,
    pub(crate) drawn_by: ResolvedRenderBackend,
    pub(crate) outside: Vec<NodeCrumb>,
    pub(crate) artifact: CompiledFigArtifact,
    pub(crate) load_diagnostics: Vec<CapabilityDiagnostic>,
}

/// Reason a display-list entry could not be encoded or assembled.
#[derive(Debug)]
pub(crate) enum EntryBuildError {
    Encode(ListEncodeError),
    TooLarge { actual: usize, limit: usize },
    ImagesTooLarge { actual: u64, limit: usize },
    InvalidHead(&'static str),
    Limit(DesignError),
}

impl fmt::Display for EntryBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(err) => write!(f, "{err}"),
            Self::TooLarge { actual, limit } => {
                write!(f, "cache entry is {actual} bytes, over limit {limit}")
            }
            Self::ImagesTooLarge { actual, limit } => {
                write!(
                    f,
                    "retained image ranges are {actual} bytes, over limit {limit}"
                )
            }
            Self::InvalidHead(what) => write!(f, "invalid cache entry head ({what})"),
            Self::Limit(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EntryBuildError {}

/// An entry in memory, read or just made; charged to the metadata budget.
#[derive(Debug)]
pub(crate) struct FrameEntry {
    head: EntryHead,
    bytes: Vec<u8>,
    list_range: Range<usize>,
    nodes_range: Range<usize>,
    _reservation: MemoryReservation,
}

impl FrameEntry {
    /// Verifies magic, version, SHA-256 checksum, section lengths, and head invariants before accepting `bytes`.
    pub(crate) fn parse(
        bytes: Vec<u8>,
        mut charge: MemoryReservation,
    ) -> Result<Self, ListDecodeError> {
        if bytes.len() > MAX_LIST_ENTRY_BYTES {
            return Err(ListDecodeError::Limit(DesignError::LimitExceeded {
                limit: "MAX_LIST_ENTRY_BYTES",
                actual: bytes.len() as u64,
                max: MAX_LIST_ENTRY_BYTES as u64,
            }));
        }
        if bytes.len() < HEADER_BYTES + CHECKSUM_BYTES {
            return Err(ListDecodeError::Truncated { at: bytes.len() });
        }
        if &bytes[..8] != ENTRY_MAGIC {
            return Err(ListDecodeError::Invalid {
                what: "entry magic",
                at: 0,
            });
        }
        let version = read_u32_le(&bytes, 8)?;
        if version != DL_CACHE_FORMAT_VERSION {
            return Err(ListDecodeError::Invalid {
                what: "entry format version",
                at: 8,
            });
        }

        // Check SHA-256 over the entire header and body before parsing lengths or head bytes.
        let payload_end = bytes.len() - CHECKSUM_BYTES;
        let expected_digest: [u8; 32] = Sha256::digest(&bytes[..payload_end]).into();
        if bytes[payload_end..] != expected_digest {
            return Err(ListDecodeError::Invalid {
                what: "entry sha256 checksum",
                at: payload_end,
            });
        }

        let head_len = read_u32_le(&bytes, 12)? as usize;
        let list_len = read_u32_le(&bytes, 16)? as usize;
        let nodes_len = read_u32_le(&bytes, 20)? as usize;
        let head_end = HEADER_BYTES
            .checked_add(head_len)
            .ok_or(ListDecodeError::Invalid {
                what: "head length overflow",
                at: 12,
            })?;
        let list_end = head_end
            .checked_add(list_len)
            .ok_or(ListDecodeError::Invalid {
                what: "list length overflow",
                at: 16,
            })?;
        let nodes_end = list_end
            .checked_add(nodes_len)
            .ok_or(ListDecodeError::Invalid {
                what: "nodes length overflow",
                at: 20,
            })?;
        if nodes_end != payload_end {
            return Err(ListDecodeError::Invalid {
                what: "entry section lengths",
                at: 12,
            });
        }

        let mut reader = Reader::new(&bytes[HEADER_BYTES..head_end]);
        let head = decode_head(&mut reader, &mut charge)?;
        reader.finish()?;
        validate_entry_head(&head)?;

        Ok(Self {
            head,
            bytes,
            list_range: head_end..list_end,
            nodes_range: list_end..nodes_end,
            _reservation: charge,
        })
    }

    /// Encodes `list` and its node section and assembles a verified entry charged to `metadata`.
    #[cfg(test)]
    pub(crate) fn encode(
        head: EntryHead,
        list: &DisplayList,
        metadata: &RequestMemoryBudget,
    ) -> Result<Self, EntryBuildError> {
        let mut list_bytes = Vec::new();
        let mut list_writer = Writer::new(&mut list_bytes, MAX_LIST_ENTRY_BYTES);
        encode_list(list, &mut list_writer).map_err(EntryBuildError::Encode)?;

        let mut nodes_bytes = Vec::new();
        let remaining = MAX_LIST_ENTRY_BYTES.saturating_sub(list_bytes.len());
        let mut nodes_writer = Writer::new(&mut nodes_bytes, remaining);
        encode_nodes(list, &mut nodes_writer).map_err(EntryBuildError::Encode)?;

        Self::assemble(head, &list_bytes, &nodes_bytes, metadata)
    }

    /// Assembles an entry from pre-encoded list and nodes sections, charged to `metadata`.
    pub(crate) fn assemble(
        head: EntryHead,
        list_bytes: &[u8],
        nodes_bytes: &[u8],
        metadata: &RequestMemoryBudget,
    ) -> Result<Self, EntryBuildError> {
        validate_entry_head(&head).map_err(|err| match err {
            ListDecodeError::Limit(DesignError::LimitExceeded {
                limit: "MAX_VERIFIED_IMAGE_BYTES",
                actual,
                ..
            }) => EntryBuildError::ImagesTooLarge {
                actual,
                limit: MAX_VERIFIED_IMAGE_BYTES,
            },
            ListDecodeError::Limit(other) => EntryBuildError::Limit(other),
            ListDecodeError::Invalid { what, .. } => EntryBuildError::InvalidHead(what),
            ListDecodeError::TooDeep { .. } => EntryBuildError::InvalidHead("nesting depth"),
            ListDecodeError::Truncated { .. } => EntryBuildError::InvalidHead("truncated head"),
        })?;

        let mut head_bytes = Vec::new();
        let mut head_writer = Writer::new(&mut head_bytes, MAX_LIST_ENTRY_BYTES);
        encode_head(&head, &mut head_writer).map_err(EntryBuildError::Encode)?;

        let total_len = HEADER_BYTES
            .checked_add(head_bytes.len())
            .and_then(|n| n.checked_add(list_bytes.len()))
            .and_then(|n| n.checked_add(nodes_bytes.len()))
            .and_then(|n| n.checked_add(CHECKSUM_BYTES))
            .ok_or(EntryBuildError::TooLarge {
                actual: usize::MAX,
                limit: MAX_LIST_ENTRY_BYTES,
            })?;
        if total_len > MAX_LIST_ENTRY_BYTES {
            return Err(EntryBuildError::TooLarge {
                actual: total_len,
                limit: MAX_LIST_ENTRY_BYTES,
            });
        }

        let head_len = u32::try_from(head_bytes.len()).map_err(|_| EntryBuildError::TooLarge {
            actual: head_bytes.len(),
            limit: u32::MAX as usize,
        })?;
        let list_len = u32::try_from(list_bytes.len()).map_err(|_| EntryBuildError::TooLarge {
            actual: list_bytes.len(),
            limit: u32::MAX as usize,
        })?;
        let nodes_len =
            u32::try_from(nodes_bytes.len()).map_err(|_| EntryBuildError::TooLarge {
                actual: nodes_bytes.len(),
                limit: u32::MAX as usize,
            })?;

        let reservation = metadata
            .try_reserve(total_len)
            .map_err(EntryBuildError::Limit)?;
        let mut bytes = Vec::with_capacity(total_len);
        bytes.extend_from_slice(ENTRY_MAGIC);
        bytes.extend_from_slice(&DL_CACHE_FORMAT_VERSION.to_le_bytes());
        bytes.extend_from_slice(&head_len.to_le_bytes());
        bytes.extend_from_slice(&list_len.to_le_bytes());
        bytes.extend_from_slice(&nodes_len.to_le_bytes());
        let head_start = bytes.len();
        bytes.extend_from_slice(&head_bytes);
        let list_start = bytes.len();
        bytes.extend_from_slice(list_bytes);
        let nodes_start = bytes.len();
        bytes.extend_from_slice(nodes_bytes);
        let nodes_end = bytes.len();
        debug_assert_eq!(head_start, HEADER_BYTES);
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        bytes.extend_from_slice(&digest);

        Ok(Self {
            head,
            bytes,
            list_range: list_start..nodes_start,
            nodes_range: nodes_start..nodes_end,
            _reservation: reservation,
        })
    }

    pub(crate) fn head(&self) -> &EntryHead {
        &self.head
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Decodes only the display-list section; the node table and details section is never touched.
    pub(crate) fn list(
        &self,
        budget: &RequestMemoryBudget,
    ) -> Result<DisplayList, ListDecodeError> {
        decode_list(&self.bytes[self.list_range.clone()], budget)
    }

    /// Decodes the display-list section and attaches the node provenance and details section.
    pub(crate) fn list_with_nodes(
        &self,
        budget: &RequestMemoryBudget,
        metadata: &RequestMemoryBudget,
    ) -> Result<DisplayList, ListDecodeError> {
        let mut list = self.list(budget)?;
        decode_nodes(&mut list, &self.bytes[self.nodes_range.clone()], metadata)?;
        Ok(list)
    }
}

/// Returns `(len, sha256)` of the container dependency named by `head.container`, if present as `Content`.
pub(crate) fn container_dependency(head: &EntryHead) -> Option<(u64, &str)> {
    head.dependencies
        .iter()
        .find(|dep| dep.path == head.container)
        .and_then(|dep| match &dep.state {
            DependencyState::Content { len, sha256 } => Some((*len, sha256.as_str())),
            DependencyState::Exists(_) | DependencyState::Listing { .. } => None,
        })
}

/// Validates stored image archive ranges against `container_len`, deduplicates identical ranges, and enforces `MAX_VERIFIED_IMAGE_BYTES`.
pub(crate) fn verified_image_ranges(
    images: &[StoredImage],
    container_len: u64,
) -> Result<(Vec<Range<u64>>, u64), ListDecodeError> {
    let mut ranges = Vec::new();
    for StoredImage {
        key: _,
        entry,
        thumbnail: _,
    } in images
    {
        let Some(archive) = entry else {
            continue;
        };
        let ArchiveEntry {
            name: _,
            method,
            crc32: _,
            compressed_size,
            uncompressed_size,
            bytes,
        } = archive;
        match *method {
            ZIP_METHOD_STORE if compressed_size != uncompressed_size => {
                return Err(ListDecodeError::Invalid {
                    what: "stored image size mismatch",
                    at: 0,
                });
            }
            ZIP_METHOD_STORE | ZIP_METHOD_DEFLATE => {}
            _ => {
                return Err(ListDecodeError::Invalid {
                    what: "unsupported image zip method",
                    at: 0,
                });
            }
        }
        if bytes.start >= bytes.end || bytes.end > container_len {
            return Err(ListDecodeError::Invalid {
                what: "image range outside container",
                at: 0,
            });
        }
        let span_len = bytes.end - bytes.start;
        if *compressed_size > span_len {
            return Err(ListDecodeError::Invalid {
                what: "image compressed_size exceeds range",
                at: 0,
            });
        }
        ranges.push(bytes.clone());
    }
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    ranges.dedup();
    if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err(ListDecodeError::Invalid {
            what: "overlapping image ranges",
            at: 0,
        });
    }
    let total: u64 = ranges.iter().map(|r| r.end - r.start).sum();
    if total > MAX_VERIFIED_IMAGE_BYTES as u64 {
        return Err(ListDecodeError::Limit(DesignError::LimitExceeded {
            limit: "MAX_VERIFIED_IMAGE_BYTES",
            actual: total,
            max: MAX_VERIFIED_IMAGE_BYTES as u64,
        }));
    }
    Ok((ranges, total))
}

fn validate_entry_head(head: &EntryHead) -> Result<(), ListDecodeError> {
    let [w, h] = head.frame.size;
    if !w.is_finite() || !h.is_finite() || w < 0.0 || h < 0.0 {
        return Err(ListDecodeError::Invalid {
            what: "frame size",
            at: 0,
        });
    }
    if head.container.is_empty() {
        return Err(ListDecodeError::Invalid {
            what: "empty container path",
            at: 0,
        });
    }
    let mut dep_paths = BTreeSet::new();
    for dep in &head.dependencies {
        if !dep_paths.insert(dep.path.as_str()) {
            return Err(ListDecodeError::Invalid {
                what: "duplicate dependency path",
                at: 0,
            });
        }
    }
    let Some((container_len, _)) = container_dependency(head) else {
        return Err(ListDecodeError::Invalid {
            what: "missing container content dependency",
            at: 0,
        });
    };
    let mut image_keys = BTreeSet::new();
    for image in &head.images {
        if !image_keys.insert(image.key.as_str()) {
            return Err(ListDecodeError::Invalid {
                what: "duplicate image key",
                at: 0,
            });
        }
    }
    verified_image_ranges(&head.images, container_len)?;
    Ok(())
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, ListDecodeError> {
    bytes
        .get(offset..)
        .and_then(|slice| slice.first_chunk::<4>())
        .map(|&arr| u32::from_le_bytes(arr))
        .ok_or(ListDecodeError::Truncated { at: offset })
}

fn encode_head(head: &EntryHead, out: &mut Writer<'_>) -> Result<(), ListEncodeError> {
    let EntryHead {
        key,
        dependencies,
        container,
        images,
        emoji_fonts,
        frame,
        halo_pad,
        drawn_by,
        outside,
        artifact,
        load_diagnostics,
    } = head;

    out.write_bytes(key)?;

    out.write_len(dependencies.len())?;
    for dep in dependencies {
        let Dependency { path, state } = dep;
        out.write_str(path)?;
        match state {
            DependencyState::Exists(present) => {
                out.write_u8(0)?;
                out.write_bool(*present)?;
            }
            DependencyState::Content { len, sha256 } => {
                out.write_u8(1)?;
                out.write_u64(*len)?;
                out.write_str(sha256)?;
            }
            DependencyState::Listing { sha256, cap } => {
                out.write_u8(2)?;
                out.write_str(sha256)?;
                out.write_u64(*cap as u64)?;
            }
        }
    }

    out.write_str(container)?;

    out.write_len(images.len())?;
    for image in images {
        let StoredImage {
            key,
            entry,
            thumbnail,
        } = image;
        out.write_str(key)?;
        out.write_opt(entry.as_ref(), |out, archive| {
            let ArchiveEntry {
                name,
                method,
                crc32,
                compressed_size,
                uncompressed_size,
                bytes,
            } = archive;
            out.write_str(name)?;
            out.write_u16(*method)?;
            out.write_u32(*crc32)?;
            out.write_u64(*compressed_size)?;
            out.write_u64(*uncompressed_size)?;
            out.write_u64(bytes.start)?;
            out.write_u64(bytes.end)
        })?;
        out.write_opt(thumbnail.as_ref(), |out, thumb| out.write_str(thumb))?;
    }

    out.write_opt(emoji_fonts.as_ref(), |out, fp| out.write_str(fp))?;

    let FrameHead { size, background } = *frame;
    out.write_f32_2(size)?;
    out.write_opt(background.as_ref(), |out, color| {
        let ColorRgba { r, g, b, a } = *color;
        out.write_f32_4([r, g, b, a])
    })?;

    out.write_u32(*halo_pad)?;
    let backend_tag = match drawn_by {
        ResolvedRenderBackend::Cpu => 0,
        ResolvedRenderBackend::Gpu => 1,
    };
    out.write_u8(backend_tag)?;

    out.write_len(outside.len())?;
    for crumb in outside {
        let NodeCrumb {
            node_id,
            occurrence_id,
            name,
            kind,
        } = crumb;
        out.write_str(node_id.as_str())?;
        out.write_opt(occurrence_id.as_ref(), |out, occ| {
            out.write_str(occ.as_str())
        })?;
        out.write_str(name)?;
        write_node_kind(out, *kind)?;
    }

    let CompiledFigArtifact {
        path,
        sha256,
        bytes_len,
        cache_hit,
    } = artifact;
    out.write_str(path)?;
    out.write_str(sha256)?;
    out.write_u64(*bytes_len as u64)?;
    out.write_bool(*cache_hit)?;

    out.write_len(load_diagnostics.len())?;
    for diag in load_diagnostics {
        let CapabilityDiagnostic {
            code,
            node_id,
            message,
        } = diag;
        out.write_str(code)?;
        out.write_opt(node_id.as_ref(), |out, id| out.write_str(id))?;
        out.write_str(message)?;
    }
    Ok(())
}

fn charge_extra(charge: &mut MemoryReservation, extra: usize) -> Result<(), ListDecodeError> {
    if extra == 0 {
        return Ok(());
    }
    let next = charge.bytes().checked_add(extra).ok_or_else(|| {
        ListDecodeError::Limit(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: u64::MAX,
        })
    })?;
    charge.resize(next).map_err(ListDecodeError::Limit)
}

fn charge_vec<T>(charge: &mut MemoryReservation, count: usize) -> Result<(), ListDecodeError> {
    let bytes = count.checked_mul(std::mem::size_of::<T>()).ok_or_else(|| {
        ListDecodeError::Limit(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: u64::MAX,
        })
    })?;
    charge_extra(charge, bytes)
}

fn read_charged_string(
    r: &mut Reader<'_>,
    charge: &mut MemoryReservation,
) -> Result<String, ListDecodeError> {
    let slice = r.read_str_slice()?;
    charge_extra(charge, slice.len())?;
    Ok(slice.to_owned())
}

fn decode_head(
    r: &mut Reader<'_>,
    charge: &mut MemoryReservation,
) -> Result<EntryHead, ListDecodeError> {
    let key: [u8; 32] = r.read_array::<32>()?;

    let dep_count = r.read_count(6)?;
    charge_vec::<Dependency>(charge, dep_count)?;
    let mut dependencies = Vec::with_capacity(dep_count);
    for _ in 0..dep_count {
        let path = read_charged_string(r, charge)?;
        let tag_at = r.pos();
        let state = match r.read_u8()? {
            0 => DependencyState::Exists(r.read_bool()?),
            1 => DependencyState::Content {
                len: r.read_u64()?,
                sha256: read_charged_string(r, charge)?,
            },
            2 => {
                let sha256 = read_charged_string(r, charge)?;
                let cap_at = r.pos();
                let raw_cap = r.read_u64()?;
                let cap = usize::try_from(raw_cap).map_err(|_| ListDecodeError::Invalid {
                    what: "listing cap",
                    at: cap_at,
                })?;
                DependencyState::Listing { sha256, cap }
            }
            _ => {
                return Err(ListDecodeError::Invalid {
                    what: "DependencyState",
                    at: tag_at,
                });
            }
        };
        dependencies.push(Dependency { path, state });
    }

    let container = read_charged_string(r, charge)?;

    let image_count = r.read_count(6)?;
    charge_vec::<StoredImage>(charge, image_count)?;
    let mut images = Vec::with_capacity(image_count);
    for _ in 0..image_count {
        let key = read_charged_string(r, charge)?;
        let entry = r.read_opt(|r| {
            let name = read_charged_string(r, charge)?;
            let method = r.read_u16()?;
            let crc32 = r.read_u32()?;
            let compressed_size = r.read_u64()?;
            let uncompressed_size = r.read_u64()?;
            let start = r.read_u64()?;
            let end = r.read_u64()?;
            Ok(ArchiveEntry {
                name,
                method,
                crc32,
                compressed_size,
                uncompressed_size,
                bytes: start..end,
            })
        })?;
        let thumbnail = r.read_opt(|r| read_charged_string(r, charge))?;
        images.push(StoredImage {
            key,
            entry,
            thumbnail,
        });
    }

    let emoji_fonts = r.read_opt(|r| read_charged_string(r, charge))?;

    let size = r.read_f32_2()?;
    let background = r.read_opt(|r| {
        let [red, green, blue, alpha] = r.read_f32_4()?;
        Ok(ColorRgba {
            r: red,
            g: green,
            b: blue,
            a: alpha,
        })
    })?;
    let frame = FrameHead { size, background };

    let halo_pad = r.read_u32()?;
    let backend_at = r.pos();
    let drawn_by = match r.read_u8()? {
        0 => ResolvedRenderBackend::Cpu,
        1 => ResolvedRenderBackend::Gpu,
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "ResolvedRenderBackend",
                at: backend_at,
            });
        }
    };

    let crumb_count = r.read_count(10)?;
    charge_vec::<NodeCrumb>(charge, crumb_count)?;
    let mut outside = Vec::with_capacity(crumb_count);
    for _ in 0..crumb_count {
        let node_id = NodeId::new(read_charged_string(r, charge)?);
        let occurrence_id =
            r.read_opt(|r| Ok(OccurrenceId::new(read_charged_string(r, charge)?)))?;
        let name = read_charged_string(r, charge)?;
        let kind = read_node_kind(r)?;
        outside.push(NodeCrumb {
            node_id,
            occurrence_id,
            name,
            kind,
        });
    }

    let art_path = read_charged_string(r, charge)?;
    let art_sha = read_charged_string(r, charge)?;
    let len_at = r.pos();
    let raw_bytes_len = r.read_u64()?;
    let bytes_len = usize::try_from(raw_bytes_len).map_err(|_| ListDecodeError::Invalid {
        what: "artifact bytes_len",
        at: len_at,
    })?;
    let cache_hit = r.read_bool()?;
    let artifact = CompiledFigArtifact {
        path: art_path,
        sha256: art_sha,
        bytes_len,
        cache_hit,
    };

    let diag_count = r.read_count(9)?;
    charge_vec::<CapabilityDiagnostic>(charge, diag_count)?;
    let mut load_diagnostics = Vec::with_capacity(diag_count);
    for _ in 0..diag_count {
        let code = read_charged_string(r, charge)?;
        let node_id = r.read_opt(|r| read_charged_string(r, charge))?;
        let message = read_charged_string(r, charge)?;
        load_diagnostics.push(CapabilityDiagnostic {
            code,
            node_id,
            message,
        });
    }

    Ok(EntryHead {
        key,
        dependencies,
        container,
        images,
        emoji_fonts,
        frame,
        halo_pad,
        drawn_by,
        outside,
        artifact,
        load_diagnostics,
    })
}

fn write_node_kind(out: &mut Writer<'_>, kind: NodeKind) -> Result<(), ListEncodeError> {
    let tag = match kind {
        NodeKind::Document => 0,
        NodeKind::Canvas => 1,
        NodeKind::Section => 2,
        NodeKind::Frame => 3,
        NodeKind::Group => 4,
        NodeKind::Rectangle => 5,
        NodeKind::RoundedRectangle => 6,
        NodeKind::Ellipse => 7,
        NodeKind::Line => 8,
        NodeKind::Polygon => 9,
        NodeKind::Star => 10,
        NodeKind::Vector => 11,
        NodeKind::BooleanOperation => 12,
        NodeKind::Text => 13,
        NodeKind::Component => 14,
        NodeKind::ComponentSet => 15,
        NodeKind::Instance => 16,
        NodeKind::Icon => 17,
        NodeKind::Image => 18,
        NodeKind::TextPath => 19,
        NodeKind::Slice => 20,
    };
    out.write_u8(tag)
}

fn read_node_kind(r: &mut Reader<'_>) -> Result<NodeKind, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(NodeKind::Document),
        1 => Ok(NodeKind::Canvas),
        2 => Ok(NodeKind::Section),
        3 => Ok(NodeKind::Frame),
        4 => Ok(NodeKind::Group),
        5 => Ok(NodeKind::Rectangle),
        6 => Ok(NodeKind::RoundedRectangle),
        7 => Ok(NodeKind::Ellipse),
        8 => Ok(NodeKind::Line),
        9 => Ok(NodeKind::Polygon),
        10 => Ok(NodeKind::Star),
        11 => Ok(NodeKind::Vector),
        12 => Ok(NodeKind::BooleanOperation),
        13 => Ok(NodeKind::Text),
        14 => Ok(NodeKind::Component),
        15 => Ok(NodeKind::ComponentSet),
        16 => Ok(NodeKind::Instance),
        17 => Ok(NodeKind::Icon),
        18 => Ok(NodeKind::Image),
        19 => Ok(NodeKind::TextPath),
        20 => Ok(NodeKind::Slice),
        _ => Err(ListDecodeError::Invalid {
            what: "NodeKind",
            at,
        }),
    }
}

#[cfg(test)]
pub(super) fn encode_entry_unchecked(
    head: &EntryHead,
    list_bytes: &[u8],
    nodes_bytes: &[u8],
) -> Vec<u8> {
    let mut head_bytes = Vec::new();
    let mut head_writer = Writer::new(&mut head_bytes, MAX_LIST_ENTRY_BYTES);
    encode_head(head, &mut head_writer).expect("encode_head");
    let mut bytes = Vec::with_capacity(
        HEADER_BYTES + head_bytes.len() + list_bytes.len() + nodes_bytes.len() + CHECKSUM_BYTES,
    );
    bytes.extend_from_slice(ENTRY_MAGIC);
    bytes.extend_from_slice(&DL_CACHE_FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(head_bytes.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(list_bytes.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(nodes_bytes.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&head_bytes);
    bytes.extend_from_slice(list_bytes);
    bytes.extend_from_slice(nodes_bytes);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    bytes.extend_from_slice(&digest);
    bytes
}

#[cfg(test)]
#[path = "list_entry_tests.rs"]
mod tests;
