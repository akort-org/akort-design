use sha2::{Digest as _, Sha256};

use super::{
    CHECKSUM_BYTES, ENTRY_MAGIC, EntryBuildError, EntryHead, FrameEntry, HEADER_BYTES,
    MAX_LIST_ENTRY_BYTES, verified_image_ranges,
};
use crate::engine::cache::deps::{Dependency, DependencyState};
use crate::engine::resolve_document_view;
use crate::error::DesignError;
use crate::ir::{
    AkDesignDocument, ArchiveEntry, BlendMode, CapabilityDiagnostic, ColorRgba,
    CompiledFigArtifact, NodeCrumb, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint,
    PaintKind, ResolvedRenderBackend,
};
use crate::kiwi::convert::{MAX_VERIFIED_IMAGE_BYTES, StoredImage};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::codec::{DL_CACHE_FORMAT_VERSION, ListDecodeError};
use crate::raster::display_list::{DisplayList, NodeNotes, RecordInputs, record_node_frame};
use crate::raster::frame::FrameHead;
use crate::raster::resolve_standalone_target;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

fn sample_list(budget: &RequestMemoryBudget) -> DisplayList {
    let mut card = NodeRecord {
        id: NodeId::new("1:1"),
        name: "HeroCard".to_owned(),
        kind: NodeKind::Frame,
        width: 100.0,
        height: 80.0,
        ..NodeRecord::default()
    };
    card.fills.push(Paint {
        kind: PaintKind::Solid {
            color: ColorRgba {
                r: 0.2,
                g: 0.4,
                b: 0.8,
                a: 1.0,
            },
            token_ref: None,
        },
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    });
    let doc = AkDesignDocument {
        nodes: [(card.id.clone(), card)].into_iter().collect(),
        pages: vec![PageMeta {
            id: NodeId::new("0:1"),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("1:1")],
        }],
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let resolved =
        resolve_document_view(&doc, None, None, &shaper, &DesignLimits::default()).unwrap();
    let metadata = RequestMemoryBudget::new(4 * 1024 * 1024);
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: budget.clone(),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let target = resolve_standalone_target(&doc, &resolved, &NodeId::new("1:1")).unwrap();
    let (list, _) = record_node_frame(
        inputs,
        &target,
        None,
        Some(1.0),
        NodeNotes::Details { sources: None },
        &metadata,
    )
    .unwrap();
    assert_eq!(list.nodes().len(), 1);
    assert_eq!(list.node_details().len(), 1);
    list
}

fn sample_head(container_len: u64) -> EntryHead {
    EntryHead {
        key: [0xAB; 32],
        dependencies: vec![
            Dependency {
                path: "source.fig".to_owned(),
                state: DependencyState::Content {
                    len: container_len,
                    sha256: "a".repeat(64),
                },
            },
            Dependency {
                path: "missing.akdesign".to_owned(),
                state: DependencyState::Exists(false),
            },
            Dependency {
                path: "components".to_owned(),
                state: DependencyState::Listing {
                    sha256: "b".repeat(64),
                    cap: 256,
                },
            },
        ],
        container: "source.fig".to_owned(),
        images: vec![
            StoredImage {
                key: "img1".to_owned(),
                entry: Some(ArchiveEntry {
                    name: "images/abc".to_owned(),
                    method: 0,
                    crc32: 0x1234_5678,
                    compressed_size: 16,
                    uncompressed_size: 16,
                    bytes: 0..64,
                }),
                thumbnail: Some("thumb1".to_owned()),
            },
            StoredImage {
                key: "missing_img".to_owned(),
                entry: None,
                thumbnail: Some("thumb2".to_owned()),
            },
        ],
        emoji_fonts: Some("emoji-fp".to_owned()),
        frame: FrameHead {
            size: [100.0, 80.0],
            background: Some(ColorRgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            }),
        },
        halo_pad: 12,
        drawn_by: ResolvedRenderBackend::Cpu,
        outside: vec![
            NodeCrumb {
                node_id: NodeId::new("0:1"),
                occurrence_id: None,
                name: "Page 1".to_owned(),
                kind: NodeKind::Canvas,
            },
            NodeCrumb {
                node_id: NodeId::new("1:0"),
                occurrence_id: Some(OccurrenceId::new("1:0")),
                name: "Root".to_owned(),
                kind: NodeKind::Frame,
            },
        ],
        artifact: CompiledFigArtifact {
            path: "source.fig".to_owned(),
            sha256: "a".repeat(64),
            bytes_len: container_len as usize,
            cache_hit: false,
        },
        load_diagnostics: vec![CapabilityDiagnostic {
            code: "SampleDiag".to_owned(),
            node_id: Some("1:1".to_owned()),
            message: "note".to_owned(),
        }],
    }
}

fn recompute_checksum(bytes: &mut [u8]) {
    let payload_end = bytes.len() - CHECKSUM_BYTES;
    let digest: [u8; 32] = Sha256::digest(&bytes[..payload_end]).into();
    bytes[payload_end..].copy_from_slice(&digest);
}

#[test]
fn list_entry_round_trips_and_skips_nodes_during_list_decode() {
    let req_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let meta_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let list = sample_list(&req_budget);
    let head = sample_head(1024);

    let built = FrameEntry::encode(head.clone(), &list, &meta_budget).unwrap();
    assert_eq!(&built.bytes()[..8], ENTRY_MAGIC);
    let raw = built.bytes().to_vec();
    let charge = meta_budget.try_reserve(raw.len()).unwrap();
    let parsed = FrameEntry::parse(raw, charge).unwrap();
    assert_eq!(parsed.head(), &head);

    // Plain list decode must NOT decode the node table or details.
    let decoded_plain = parsed.list(&req_budget).unwrap();
    assert!(decoded_plain.nodes().is_empty());
    assert!(decoded_plain.node_details().is_empty());

    // Inspect decode attaches both provenance and node details.
    let decoded_full = parsed.list_with_nodes(&req_budget, &meta_budget).unwrap();
    assert_eq!(decoded_full.nodes().len(), 1);
    assert_eq!(decoded_full.node_details().len(), 1);
    assert_eq!(decoded_full.node_details()[0].name, "HeroCard");
}

#[test]
fn list_entry_rejects_bad_magic_version_truncation_and_flipped_bytes() {
    let req_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let meta_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let built =
        FrameEntry::encode(sample_head(1024), &sample_list(&req_budget), &meta_budget).unwrap();
    let valid = built.bytes().to_vec();

    // Every single byte flip without fixing checksum fails before parsing.
    for idx in 0..valid.len() {
        let mut damaged = valid.clone();
        damaged[idx] ^= 0x01;
        let charge = meta_budget.try_reserve(damaged.len()).unwrap();
        let err = FrameEntry::parse(damaged, charge).unwrap_err();
        assert!(
            matches!(err, ListDecodeError::Invalid { .. }),
            "byte flip at {idx} should fail as Invalid, got {err:?}"
        );
    }

    // Truncations of header and body fail cleanly.
    for cut in [
        0,
        4,
        8,
        12,
        HEADER_BYTES,
        HEADER_BYTES + 10,
        valid.len() - 1,
    ] {
        let damaged = valid[..cut].to_vec();
        let charge = meta_budget.try_reserve(damaged.len()).unwrap();
        let err = FrameEntry::parse(damaged, charge).unwrap_err();
        assert!(
            matches!(
                err,
                ListDecodeError::Truncated { .. } | ListDecodeError::Invalid { .. }
            ),
            "truncation at {cut} should fail, got {err:?}"
        );
    }

    // Bad magic even with a recomputed checksum.
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    recompute_checksum(&mut bad_magic);
    assert!(matches!(
        FrameEntry::parse(bad_magic, meta_budget.try_reserve(1).unwrap()),
        Err(ListDecodeError::Invalid {
            what: "entry magic",
            ..
        })
    ));

    // Wrong version even with a recomputed checksum.
    let mut bad_ver = valid.clone();
    bad_ver[8..12].copy_from_slice(&(DL_CACHE_FORMAT_VERSION + 1).to_le_bytes());
    recompute_checksum(&mut bad_ver);
    assert!(matches!(
        FrameEntry::parse(bad_ver, meta_budget.try_reserve(1).unwrap()),
        Err(ListDecodeError::Invalid {
            what: "entry format version",
            ..
        })
    ));

    // Trailing bytes with recomputed checksum -> section lengths mismatch.
    let mut trailing = valid.clone();
    trailing.insert(trailing.len() - CHECKSUM_BYTES, 0x00);
    recompute_checksum(&mut trailing);
    assert!(matches!(
        FrameEntry::parse(trailing, meta_budget.try_reserve(1).unwrap()),
        Err(ListDecodeError::Invalid {
            what: "entry section lengths",
            ..
        })
    ));
}

#[test]
fn list_entry_rejects_corrupt_list_or_nodes_even_with_valid_checksum() {
    let req_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let meta_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let head = sample_head(1024);

    // Corrupt list section with valid entry checksum: parse succeeds, list() fails.
    let bad_list = FrameEntry::assemble(head.clone(), b"corrupt-list", b"", &meta_budget).unwrap();
    let parsed = FrameEntry::parse(
        bad_list.bytes().to_vec(),
        meta_budget.try_reserve(bad_list.bytes().len()).unwrap(),
    )
    .unwrap();
    assert!(parsed.list(&req_budget).is_err());

    // Valid list section + corrupt nodes section: plain list() succeeds, list_with_nodes() fails.
    let valid_entry =
        FrameEntry::encode(head.clone(), &sample_list(&req_budget), &meta_budget).unwrap();
    let raw = valid_entry.bytes();
    let head_len = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
    let list_len = u32::from_le_bytes(raw[16..20].try_into().unwrap()) as usize;
    let list_slice = &raw[HEADER_BYTES + head_len..HEADER_BYTES + head_len + list_len];
    let bad_nodes = FrameEntry::assemble(head, list_slice, b"\xff\xff\xff", &meta_budget).unwrap();
    let parsed_bad_nodes = FrameEntry::parse(
        bad_nodes.bytes().to_vec(),
        meta_budget.try_reserve(bad_nodes.bytes().len()).unwrap(),
    )
    .unwrap();
    assert!(parsed_bad_nodes.list(&req_budget).is_ok());
    assert!(
        parsed_bad_nodes
            .list_with_nodes(&req_budget, &meta_budget)
            .is_err()
    );
}

#[test]
fn list_entry_enforces_64mib_entry_limit_and_128mib_image_limit() {
    let meta_budget = RequestMemoryBudget::new(128 * 1024 * 1024);
    let head = sample_head(1024);

    // Entry over 64 MiB is rejected at assemble and parse with LimitExceeded.
    let over_entry = vec![0u8; MAX_LIST_ENTRY_BYTES + 1];
    assert!(matches!(
        FrameEntry::assemble(head.clone(), &over_entry, b"", &meta_budget),
        Err(EntryBuildError::TooLarge {
            limit: MAX_LIST_ENTRY_BYTES,
            ..
        })
    ));
    let charge = meta_budget.try_reserve(over_entry.len()).unwrap();
    assert!(matches!(
        FrameEntry::parse(over_entry, charge),
        Err(ListDecodeError::Limit(DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            ..
        }))
    ));

    // Image ranges totaling over 128 MiB are rejected with MAX_VERIFIED_IMAGE_BYTES.
    let big_container = (MAX_VERIFIED_IMAGE_BYTES as u64) + 1024;
    let mut big_head = sample_head(big_container);
    let half = (MAX_VERIFIED_IMAGE_BYTES as u64 / 2) + 64;
    big_head.images = vec![
        StoredImage {
            key: "big1".to_owned(),
            entry: Some(ArchiveEntry {
                name: "images/big1".to_owned(),
                method: 0,
                crc32: 0,
                compressed_size: half - 30,
                uncompressed_size: half - 30,
                bytes: 0..half,
            }),
            thumbnail: None,
        },
        StoredImage {
            key: "big2".to_owned(),
            entry: Some(ArchiveEntry {
                name: "images/big2".to_owned(),
                method: 0,
                crc32: 0,
                compressed_size: half - 30,
                uncompressed_size: half - 30,
                bytes: half..(half * 2),
            }),
            thumbnail: None,
        },
    ];
    assert!(matches!(
        FrameEntry::assemble(big_head, b"", b"", &meta_budget),
        Err(EntryBuildError::ImagesTooLarge {
            limit: MAX_VERIFIED_IMAGE_BYTES,
            ..
        })
    ));
}

#[test]
fn list_entry_deduplicates_identical_image_ranges_and_rejects_overlaps_and_bad_heads() {
    let meta_budget = RequestMemoryBudget::new(16 * 1024 * 1024);

    // Duplicate identical archive range across two image keys is deduplicated cleanly.
    let shared_entry = ArchiveEntry {
        name: "images/shared".to_owned(),
        method: 8,
        crc32: 1,
        compressed_size: 20,
        uncompressed_size: 40,
        bytes: 10..110,
    };
    let images = vec![
        StoredImage {
            key: "k1".to_owned(),
            entry: Some(shared_entry.clone()),
            thumbnail: None,
        },
        StoredImage {
            key: "k2".to_owned(),
            entry: Some(shared_entry),
            thumbnail: None,
        },
    ];
    let (ranges, total) = verified_image_ranges(&images, 200).unwrap();
    assert_eq!(ranges, vec![10..110]);
    assert_eq!(total, 100);

    // Partial overlap is rejected.
    let overlapping = vec![
        StoredImage {
            key: "k1".to_owned(),
            entry: Some(ArchiveEntry {
                name: "images/a".to_owned(),
                method: 0,
                crc32: 0,
                compressed_size: 10,
                uncompressed_size: 10,
                bytes: 0..50,
            }),
            thumbnail: None,
        },
        StoredImage {
            key: "k2".to_owned(),
            entry: Some(ArchiveEntry {
                name: "images/b".to_owned(),
                method: 0,
                crc32: 0,
                compressed_size: 10,
                uncompressed_size: 10,
                bytes: 40..90,
            }),
            thumbnail: None,
        },
    ];
    assert!(matches!(
        verified_image_ranges(&overlapping, 200),
        Err(ListDecodeError::Invalid {
            what: "overlapping image ranges",
            ..
        })
    ));

    // Range outside container is rejected.
    let mut bad_range_head = sample_head(32);
    assert!(matches!(
        FrameEntry::assemble(bad_range_head.clone(), b"", b"", &meta_budget),
        Err(EntryBuildError::InvalidHead(
            "image range outside container"
        ))
    ));

    // Missing container dependency is rejected.
    bad_range_head.images.clear();
    bad_range_head.container = "not_in_deps.fig".to_owned();
    assert!(matches!(
        FrameEntry::assemble(bad_range_head, b"", b"", &meta_budget),
        Err(EntryBuildError::InvalidHead(
            "missing container content dependency"
        ))
    ));

    // Non-finite frame size is rejected.
    let mut nan_head = sample_head(1024);
    nan_head.frame.size = [f32::NAN, 10.0];
    assert!(matches!(
        FrameEntry::assemble(nan_head, b"", b"", &meta_budget),
        Err(EntryBuildError::InvalidHead("frame size"))
    ));
}

#[test]
fn parse_charges_decoded_head_rows_and_strings_to_metadata_budget() {
    let build_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let head = sample_head(1024);
    let built = FrameEntry::assemble(head.clone(), b"", b"", &build_budget).unwrap();
    let raw = built.bytes().to_vec();

    // Exact room for raw bytes only must fail before decode_head allocates rows and strings.
    let raw_only = RequestMemoryBudget::new(raw.len());
    let charge = raw_only.try_reserve(raw.len()).unwrap();
    let err = FrameEntry::parse(raw.clone(), charge).unwrap_err();
    assert!(
        matches!(
            err,
            ListDecodeError::Limit(DesignError::LimitExceeded { .. })
        ),
        "expected metadata limit error, got {err:?}"
    );
    assert_eq!(raw_only.current_bytes(), 0);

    // Measure exact live charge on a generous budget, then test exact cap and cap - 1.
    let generous = RequestMemoryBudget::new(16 * 1024 * 1024);
    let parsed = FrameEntry::parse(raw.clone(), generous.try_reserve(raw.len()).unwrap()).unwrap();
    let total_charged = generous.current_bytes();
    let expected_head_bytes = head.dependencies.len() * std::mem::size_of::<Dependency>()
        + head.images.len() * std::mem::size_of::<StoredImage>()
        + head.outside.len() * std::mem::size_of::<NodeCrumb>()
        + head.load_diagnostics.len() * std::mem::size_of::<CapabilityDiagnostic>()
        + head
            .dependencies
            .iter()
            .map(|d| {
                d.path.len()
                    + match &d.state {
                        DependencyState::Exists(_) => 0,
                        DependencyState::Content { sha256, .. }
                        | DependencyState::Listing { sha256, .. } => sha256.len(),
                    }
            })
            .sum::<usize>()
        + head.container.len()
        + head
            .images
            .iter()
            .map(|i| {
                i.key.len()
                    + i.entry.as_ref().map_or(0, |e| e.name.len())
                    + i.thumbnail.as_ref().map_or(0, String::len)
            })
            .sum::<usize>()
        + head.emoji_fonts.as_ref().map_or(0, String::len)
        + head
            .outside
            .iter()
            .map(|c| {
                c.node_id.as_str().len()
                    + c.occurrence_id.as_ref().map_or(0, |o| o.as_str().len())
                    + c.name.len()
            })
            .sum::<usize>()
        + head.artifact.path.len()
        + head.artifact.sha256.len()
        + head
            .load_diagnostics
            .iter()
            .map(|d| d.code.len() + d.node_id.as_ref().map_or(0, String::len) + d.message.len())
            .sum::<usize>();
    assert_eq!(total_charged, raw.len() + expected_head_bytes);
    drop(parsed);
    assert_eq!(generous.current_bytes(), 0);

    let one_short = RequestMemoryBudget::new(total_charged - 1);
    let err =
        FrameEntry::parse(raw.clone(), one_short.try_reserve(raw.len()).unwrap()).unwrap_err();
    assert!(matches!(
        err,
        ListDecodeError::Limit(DesignError::LimitExceeded { .. })
    ));
    assert_eq!(one_short.current_bytes(), 0);

    let exact = RequestMemoryBudget::new(total_charged);
    let parsed = FrameEntry::parse(raw.clone(), exact.try_reserve(raw.len()).unwrap()).unwrap();
    assert_eq!(exact.current_bytes(), total_charged);
    drop(parsed);
    assert_eq!(exact.current_bytes(), 0);
}
