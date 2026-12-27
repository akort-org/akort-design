use std::collections::BTreeMap;
use std::mem::{size_of, take};

use crate::ir::{
    DerivedSymbolText, DerivedTextData, DerivedTextGlyph, FieldPresenceMask,
    LegacyDerivedTextEntry, PluginDataRecord, RawBlobRef, SavedLayoutGeometry, StoredStyleColor,
    WireBlobSlice, WireGuid, WireNodeSlice,
};

const MAX_TRACKED_DEPTH: usize = 128;
/// Longer than every key the scanner compares with, so an overlong key can never match.
const KEY_CAPTURE_BYTES: usize = 32;

/// Which envelope field the scanner is inside; it selects the Rust type the JSON parses into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    /// Root tokens, unknown keys, and `raw_node_changes`: charged as `PropertyValue` trees.
    Untyped,
    NodeUnmodeledFields,
    Bytes,
    WireStore,
    FieldPresence,
    DerivedText,
    DerivedSymbolText,
    SavedGeometry,
    BlobRefs,
    GuidsByName,
    StringMap,
    ModeOrder,
    PluginData,
    SharedPluginData,
}

impl Section {
    fn of_top_level_key(key: &[u8]) -> Self {
        match key {
            b"schema_blob" | b"container_version" | b"color_profile" | b"text_level" => Self::Bytes,
            b"wire_store" => Self::WireStore,
            b"node_unmodeled_fields" => Self::NodeUnmodeledFields,
            b"node_field_presence" => Self::FieldPresence,
            b"derived_text" => Self::DerivedText,
            b"derived_symbol_text" => Self::DerivedSymbolText,
            b"saved_geometry" => Self::SavedGeometry,
            b"blobs" | b"extra_blobs" => Self::BlobRefs,
            b"resource_guids" | b"source_to_wire" => Self::GuidsByName,
            b"mode_order" => Self::ModeOrder,
            b"plugin_data" => Self::PluginData,
            b"shared_plugin_data" => Self::SharedPluginData,
            b"preserved_videos"
            | b"asset_wire_to_sha256"
            | b"image_thumbnails"
            | b"baseline_node_digests"
            | b"baseline_collection_digests"
            | b"baseline_variable_digests"
            | b"baseline_style_digests" => Self::StringMap,
            _ => Self::Untyped,
        }
    }

    fn is_typed(self) -> bool {
        !matches!(self, Self::Untyped | Self::NodeUnmodeledFields)
    }
}

/// What a JSON container allocates in the typed envelope structs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    /// A struct, a fixed-size tuple, or a value serde skips.
    Inline,
    Tree {
        entry_bytes: usize,
    },
    /// `scalar` applies when every element is a number or string; `extra` matches `estimated_heap_bytes`.
    Vec {
        compound: usize,
        scalar: usize,
        extra: u64,
    },
}

const fn entry_bytes<K, V>() -> usize {
    size_of::<K>() + size_of::<V>()
}

/// `level` 1 is the section value itself, 2 its direct children, and so on.
fn object_container(section: Section, level: usize) -> Container {
    let entry_bytes = match (section, level) {
        (Section::WireStore, 2) => entry_bytes::<WireGuid, Vec<WireNodeSlice>>(),
        (Section::FieldPresence, 1) => entry_bytes::<WireGuid, FieldPresenceMask>(),
        (Section::DerivedText, 1) => entry_bytes::<WireGuid, DerivedTextData>()
            .max(entry_bytes::<WireGuid, LegacyDerivedTextEntry>()),
        (Section::DerivedText, 3) => entry_bytes::<u32, StoredStyleColor>(),
        (Section::DerivedSymbolText, 1) => entry_bytes::<String, DerivedSymbolText>(),
        (Section::SavedGeometry, 1) => entry_bytes::<WireGuid, SavedLayoutGeometry>(),
        (Section::BlobRefs, 1) => entry_bytes::<u32, RawBlobRef>(),
        (Section::GuidsByName, 1) => entry_bytes::<String, WireGuid>(),
        (Section::StringMap, 1) | (Section::SharedPluginData, 3) => entry_bytes::<String, String>(),
        (Section::ModeOrder, 1) => entry_bytes::<String, Vec<String>>(),
        (Section::PluginData, 1) => entry_bytes::<WireGuid, Vec<PluginDataRecord>>(),
        (Section::SharedPluginData, 1) => entry_bytes::<WireGuid, BTreeMap<String, String>>(),
        (Section::SharedPluginData, 2) => entry_bytes::<String, BTreeMap<String, String>>(),
        _ => return Container::Inline,
    };
    Container::Tree { entry_bytes }
}

fn array_container(section: Section, level: usize) -> Container {
    let (compound, scalar, extra) = match (section, level) {
        (Section::FieldPresence, 3) => {
            return Container::Tree {
                entry_bytes: size_of::<String>(),
            };
        }
        // Base64 fields also accept a legacy `[u8]` array.
        (Section::Bytes, 1) => (0, size_of::<u8>(), 0),
        (Section::WireStore, 2) => (size_of::<WireBlobSlice>(), size_of::<u8>(), 0),
        (Section::WireStore, 3) => (size_of::<WireNodeSlice>(), 0, 0),
        (Section::DerivedText | Section::DerivedSymbolText, 3) => {
            (size_of::<DerivedTextGlyph>(), size_of::<u32>(), 0)
        }
        (Section::DerivedText | Section::DerivedSymbolText, 5) => (0, size_of::<u32>(), 0),
        (Section::ModeOrder, 2) => (0, size_of::<String>(), 32),
        (Section::PluginData, 2) => (size_of::<PluginDataRecord>(), 0, 72),
        _ => return Container::Inline,
    };
    Container::Vec {
        compound,
        scalar,
        extra,
    }
}

/// Upper bound for a `BTreeMap`/`BTreeSet` built by inserting `entries` items one at a time.
fn tree_heap_bytes(entry_bytes: usize, entries: u64) -> u64 {
    const SLOTS_PER_NODE: usize = 11;
    // Parent link, lengths and 12 child edges, plus alignment padding.
    const NODE_OVERHEAD_BYTES: usize = 128;
    // Splitting a full 11-slot node leaves at least 5 entries on each side; only the root can hold fewer.
    const MIN_ENTRIES_PER_NODE: u64 = 5;
    // Both floors keep the bound above `PreservedFigData::estimated_heap_bytes`.
    const FIRST_NODE_FLOOR: u64 = 640;
    const ENTRY_FLOOR: u64 = 96;

    if entries == 0 {
        return 0;
    }
    let node = entry_bytes
        .saturating_mul(SLOTS_PER_NODE)
        .saturating_add(NODE_OVERHEAD_BYTES) as u64;
    let per_entry = node.div_ceil(MIN_ENTRIES_PER_NODE).max(ENTRY_FLOOR);
    node.max(FIRST_NODE_FLOOR)
        .saturating_add(entries.saturating_mul(per_entry))
}

/// [`tree_heap_bytes`] for a concrete map type.
pub(crate) fn map_heap_bytes<K, V>(entries: usize) -> u64 {
    tree_heap_bytes(entry_bytes::<K, V>(), entries as u64)
}

/// Final buffer of a pushed-to `Vec`, and the old buffer still alive during its last growth.
fn vec_heap_bytes(elem_bytes: usize, len: u64) -> (u64, u64) {
    if elem_bytes == 0 || len == 0 {
        return (0, 0);
    }
    // `Vec` starts at 8 slots for bytes and 4 for larger elements, then doubles.
    let min_capacity = if elem_bytes == 1 { 8 } else { 4 };
    let capacity = len
        .max(min_capacity)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX);
    let bytes = capacity.saturating_mul(elem_bytes as u64);
    let old_bytes = if capacity > min_capacity {
        bytes / 2
    } else {
        0
    };
    (bytes, old_bytes)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TokenCounts {
    non_empty_objects: u64,
    empty_objects: u64,
    arrays: u64,
    elements: u64,
    strings: u64,
    plain_string_bytes: u64,
    escaped_string_bytes: u64,
}

impl TokenCounts {
    fn conservative_bytes(self) -> u64 {
        const BYTES_PER_ELEMENT: u64 = 160;
        const BYTES_PER_NON_EMPTY_OBJECT: u64 = 1024;
        const BYTES_PER_EMPTY_OBJECT: u64 = 64;
        const BYTES_PER_ARRAY: u64 = 384;
        const BYTES_PER_STRING_HEADER: u64 = 64;
        const BYTES_PER_PLAIN_STRING_BYTE: u64 = 2;
        const BYTES_PER_ESCAPED_STRING_BYTE: u64 = 4;

        [
            (self.elements, BYTES_PER_ELEMENT),
            (self.non_empty_objects, BYTES_PER_NON_EMPTY_OBJECT),
            (self.empty_objects, BYTES_PER_EMPTY_OBJECT),
            (self.arrays, BYTES_PER_ARRAY),
            (self.strings, BYTES_PER_STRING_HEADER),
            (self.plain_string_bytes, BYTES_PER_PLAIN_STRING_BYTE),
            (self.escaped_string_bytes, BYTES_PER_ESCAPED_STRING_BYTE),
        ]
        .into_iter()
        .fold(0, |total: u64, (count, rate)| {
            total.saturating_add(count.saturating_mul(rate))
        })
    }
}

/// Structural findings that decide which envelope struct can hold the sidecar without loss.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidecarFacts {
    pub(crate) raw_node_changes: bool,
    pub(crate) blobs: bool,
    pub(crate) derived_symbol_text: bool,
    pub(crate) derived_text_raw_json: bool,
    /// Some `derived_text` entry has a key that `LegacyDerivedTextEntry` does not have.
    pub(crate) derived_text_modern_key: bool,
    /// Some `node_unmodeled_fields` value is not exactly `{"kiwi_bytes":"<b64>"}`.
    pub(crate) unmodeled_not_plain: bool,
    /// An escaped key at a level where legacy keys live; it may spell any of them.
    pub(crate) escaped_legacy_level_key: bool,
    pub(crate) malformed: bool,
}

impl SidecarFacts {
    pub(crate) fn needs_legacy_parse(&self) -> bool {
        self.raw_node_changes
            || self.blobs
            || self.derived_text_raw_json
            || self.unmodeled_not_plain
            || self.escaped_legacy_level_key
            || self.malformed
    }

    /// True when the sidecar may hold fields that `LegacyPreservedEnvelope` does not have.
    pub(crate) fn has_fields_missing_in_legacy(&self) -> bool {
        self.derived_symbol_text
            || self.derived_text_modern_key
            || self.escaped_legacy_level_key
            || self.malformed
    }
}

/// Result of one scan: heap bounds for both parse modes plus [`SidecarFacts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidecarScan {
    parsed_bytes: u64,
    max_string_bytes: u64,
    max_escaped_string_bytes: u64,
    pub(crate) facts: SidecarFacts,
}

impl SidecarScan {
    /// Heap bound for `serde_json::from_slice`, excluding the slice.
    pub(crate) fn slice_peak_bytes(&self) -> u64 {
        // Only escaped strings use scratch; old plus new buffer stay below 3x the decoded length.
        let scratch = match self.max_escaped_string_bytes {
            0 => 0,
            len => len.max(8).saturating_mul(3),
        };
        self.parsed_bytes.saturating_add(scratch)
    }

    /// Heap bound for `serde_json::from_reader`, excluding the I/O buffer.
    pub(crate) fn reader_peak_bytes(&self) -> u64 {
        // Every string is pushed byte by byte into one scratch `Vec` that lives for the whole parse.
        let (scratch, old_scratch) = vec_heap_bytes(size_of::<u8>(), self.max_string_bytes);
        self.parsed_bytes
            .saturating_add(scratch)
            .saturating_add(old_scratch)
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Frame {
    is_array: bool,
    expect_key: bool,
    has_compound_child: bool,
    members: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct OpenString {
    active: bool,
    is_key: bool,
    after_backslash: bool,
    has_escape: bool,
    bytes: u64,
}

#[derive(Debug)]
struct KeyCapture {
    buf: [u8; KEY_CAPTURE_BYTES],
    len: usize,
}

impl KeyCapture {
    fn push(&mut self, byte: u8) {
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = byte;
        }
        self.len = self.len.saturating_add(1);
    }

    /// Raw key bytes, or an empty slice when the key was too long to be a known one.
    fn as_slice(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or_default()
    }
}

/// Incremental JSON shape scanner with constant memory; chunk boundaries may fall anywhere.
#[derive(Debug)]
pub(crate) struct SidecarScanner {
    total_bytes: u64,
    frames: [Frame; MAX_TRACKED_DEPTH],
    depth: usize,
    has_content: bool,
    root_is_object: bool,
    root_closed: bool,
    active_section: Section,
    pending_section: Section,
    await_top_colon: bool,
    string: OpenString,
    key: KeyCapture,
    /// Every token, for the malformed fallback.
    all_tokens: TokenCounts,
    untyped: TokenCounts,
    derived_text: TokenCounts,
    typed_bytes: u64,
    derived_text_typed_bytes: u64,
    /// Only one `Vec` grows at a time, so the largest old buffer is charged once.
    max_growth_overlap: u64,
    max_string_bytes: u64,
    max_escaped_string_bytes: u64,
    facts: SidecarFacts,
}

impl SidecarScanner {
    pub(crate) fn new() -> Self {
        Self {
            total_bytes: 0,
            frames: [Frame::default(); MAX_TRACKED_DEPTH],
            depth: 0,
            has_content: false,
            root_is_object: false,
            root_closed: false,
            active_section: Section::Untyped,
            pending_section: Section::Untyped,
            await_top_colon: false,
            string: OpenString::default(),
            key: KeyCapture {
                buf: [0; KEY_CAPTURE_BYTES],
                len: 0,
            },
            all_tokens: TokenCounts::default(),
            untyped: TokenCounts::default(),
            derived_text: TokenCounts::default(),
            typed_bytes: 0,
            derived_text_typed_bytes: 0,
            max_growth_overlap: 0,
            max_string_bytes: 0,
            max_escaped_string_bytes: 0,
            facts: SidecarFacts::default(),
        }
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        for &byte in chunk {
            if self.string.active {
                self.push_string_byte(byte);
            } else if !byte.is_ascii_whitespace() {
                self.push_token(byte);
            }
        }
    }

    pub(crate) fn finish(mut self) -> SidecarScan {
        if self.string.active || self.depth != 0 || !self.has_content {
            self.facts.malformed = true;
        }
        if self.string.active {
            self.end_string();
        }
        let open_objects = self
            .frames
            .iter()
            .take(self.depth)
            .filter(|frame| !frame.is_array)
            .count() as u64;
        let root_elements = u64::from(self.has_content);
        for counts in [&mut self.all_tokens, &mut self.untyped] {
            counts.non_empty_objects = counts.non_empty_objects.saturating_add(open_objects);
            counts.elements = counts.elements.saturating_add(root_elements);
        }

        let parsed_bytes = if self.facts.malformed {
            self.all_tokens.conservative_bytes().max(self.total_bytes)
        } else {
            let holds_raw_json =
                self.facts.derived_text_raw_json || self.facts.escaped_legacy_level_key;
            let derived_text_bytes = if holds_raw_json {
                self.derived_text
                    .conservative_bytes()
                    .max(self.derived_text_typed_bytes)
            } else {
                self.derived_text_typed_bytes
            };
            self.untyped
                .conservative_bytes()
                .saturating_add(self.typed_bytes)
                .saturating_add(derived_text_bytes)
                .saturating_add(self.max_growth_overlap)
        };
        SidecarScan {
            parsed_bytes,
            max_string_bytes: self.max_string_bytes,
            max_escaped_string_bytes: self.max_escaped_string_bytes,
            facts: self.facts,
        }
    }

    fn section(&self) -> Section {
        if self.facts.malformed {
            Section::Untyped
        } else {
            self.active_section
        }
    }

    fn count(&mut self, section: Section, bump: impl Fn(&mut TokenCounts)) {
        bump(&mut self.all_tokens);
        match section {
            Section::Untyped | Section::NodeUnmodeledFields => bump(&mut self.untyped),
            Section::DerivedText => bump(&mut self.derived_text),
            _ => {}
        }
    }

    fn charge_typed(&mut self, section: Section, bytes: u64) {
        let total = if section == Section::DerivedText {
            &mut self.derived_text_typed_bytes
        } else {
            &mut self.typed_bytes
        };
        *total = total.saturating_add(bytes);
    }

    fn push_string_byte(&mut self, byte: u8) {
        if self.string.after_backslash {
            self.string.after_backslash = false;
        } else if byte == b'\\' {
            self.string.after_backslash = true;
            self.string.has_escape = true;
        } else if byte == b'"' {
            self.end_string();
            return;
        }
        self.string.bytes = self.string.bytes.saturating_add(1);
        if self.string.is_key {
            self.key.push(byte);
        }
    }

    fn end_string(&mut self) {
        // Base64 decoding rounds its buffer up to a multiple of 3 bytes.
        const BASE64_ROUND_UP_BYTES: u64 = 3;

        let string = take(&mut self.string);
        let section = self.section();
        self.max_string_bytes = self.max_string_bytes.max(string.bytes);
        if string.has_escape {
            self.max_escaped_string_bytes = self.max_escaped_string_bytes.max(string.bytes);
        }
        self.count(section, |counts| {
            let total = if string.has_escape {
                &mut counts.escaped_string_bytes
            } else {
                &mut counts.plain_string_bytes
            };
            *total = total.saturating_add(string.bytes);
        });
        if section.is_typed() {
            let level = self.depth.saturating_sub(1);
            // Decoded text is never longer than its raw JSON form; struct field names are not kept.
            let bytes = if !string.is_key {
                string.bytes.saturating_add(BASE64_ROUND_UP_BYTES)
            } else if object_container(section, level) == Container::Inline {
                0
            } else {
                string.bytes
            };
            self.charge_typed(section, bytes);
        }
        if string.is_key && !self.facts.malformed {
            self.end_key(section, string.has_escape);
        }
    }

    fn end_key(&mut self, section: Section, has_escape: bool) {
        let key = self.key.as_slice();
        match (section, self.depth) {
            (_, 1) => {
                self.await_top_colon = true;
                if has_escape {
                    self.facts.escaped_legacy_level_key = true;
                    self.pending_section = Section::Untyped;
                    return;
                }
                self.pending_section = Section::of_top_level_key(key);
                match key {
                    b"raw_node_changes" => self.facts.raw_node_changes = true,
                    b"blobs" => self.facts.blobs = true,
                    b"derived_symbol_text" => self.facts.derived_symbol_text = true,
                    _ => {}
                }
            }
            (Section::DerivedText, 3) if has_escape => {
                self.facts.escaped_legacy_level_key = true;
            }
            (Section::DerivedText, 3) => match key {
                b"raw_json" => self.facts.derived_text_raw_json = true,
                b"truncation_start_index" | b"is_blank_layout" | b"style_overrides" => {
                    self.facts.derived_text_modern_key = true;
                }
                _ => {}
            },
            (Section::NodeUnmodeledFields, 4) if has_escape || key != b"kiwi_bytes" => {
                self.facts.unmodeled_not_plain = true;
            }
            _ => {}
        }
    }

    fn push_token(&mut self, byte: u8) {
        if !self.has_content {
            self.has_content = true;
            self.root_is_object = byte == b'{';
            self.facts.malformed = !matches!(byte, b'{' | b'[');
        } else if self.root_closed {
            self.facts.malformed = true;
        }
        if self.at_top_level() {
            let root = self.frames[0];
            let closes_empty_root = byte == b'}' && root.members == 0;
            if (root.expect_key && byte != b'"' && !closes_empty_root)
                || self.await_top_colon != (byte == b':')
            {
                self.facts.malformed = true;
            }
        }

        let section = self.section();
        let mut is_key = false;
        let mut is_first_member = false;
        if let Some(frame) = self.top_frame() {
            is_key = byte == b'"' && frame.expect_key;
            if frame.members == 0 && !matches!(byte, b']' | b'}') {
                frame.members = 1;
                is_first_member = true;
            }
            if matches!(byte, b'{' | b'[') {
                frame.has_compound_child = true;
            }
            match byte {
                b'"' => frame.expect_key = false,
                b',' => {
                    frame.expect_key = !frame.is_array;
                    frame.members = frame.members.saturating_add(1);
                }
                _ => {}
            }
        }
        if is_first_member {
            self.count(section, |counts| {
                counts.elements = counts.elements.saturating_add(1);
            });
        }
        if section == Section::NodeUnmodeledFields && !is_key {
            self.check_unmodeled_value(byte);
        }

        match byte {
            b'"' => {
                self.count(section, |counts| {
                    counts.strings = counts.strings.saturating_add(1);
                });
                self.key.len = 0;
                self.string = OpenString {
                    active: true,
                    is_key,
                    ..OpenString::default()
                };
            }
            b'{' | b'[' => self.open_container(byte == b'[', section),
            b'}' | b']' => self.close_container(byte == b']', section),
            b':' if self.at_top_level() => {
                self.await_top_colon = false;
                self.active_section = self.pending_section;
            }
            b',' => {
                let section = if self.at_top_level() {
                    self.active_section = Section::Untyped;
                    self.pending_section = Section::Untyped;
                    Section::Untyped
                } else {
                    section
                };
                self.count(section, |counts| {
                    counts.elements = counts.elements.saturating_add(1);
                });
            }
            _ => {}
        }
    }

    fn at_top_level(&self) -> bool {
        self.depth == 1 && self.root_is_object && !self.facts.malformed
    }

    fn top_frame(&mut self) -> Option<&mut Frame> {
        self.frames.get_mut(self.depth.checked_sub(1)?)
    }

    fn check_unmodeled_value(&mut self, byte: u8) {
        let is_plain = match (self.depth, byte) {
            (_, b',' | b':' | b'}' | b']') => true,
            (3, _) => byte == b'{',
            (4, _) => byte == b'"',
            _ => true,
        };
        if !is_plain {
            self.facts.unmodeled_not_plain = true;
        }
    }

    fn open_container(&mut self, is_array: bool, section: Section) {
        if is_array {
            self.count(section, |counts| {
                counts.arrays = counts.arrays.saturating_add(1);
            });
        }
        if let Some(slot) = self.frames.get_mut(self.depth) {
            *slot = Frame {
                is_array,
                expect_key: !is_array,
                ..Frame::default()
            };
            self.depth += 1;
            return;
        }
        self.facts.malformed = true;
        if !is_array {
            self.count(section, |counts| {
                counts.non_empty_objects = counts.non_empty_objects.saturating_add(1);
            });
        }
    }

    fn close_container(&mut self, is_array: bool, section: Section) {
        let Some(level) = self.depth.checked_sub(1) else {
            self.facts.malformed = true;
            return;
        };
        let frame = self.frames[level];
        if frame.is_array != is_array {
            self.facts.malformed = true;
            return;
        }
        let section = if level == 0 {
            Section::Untyped
        } else {
            section
        };
        if !is_array {
            self.count(section, |counts| {
                let total = if frame.members == 0 {
                    &mut counts.empty_objects
                } else {
                    &mut counts.non_empty_objects
                };
                *total = total.saturating_add(1);
            });
        }
        if section.is_typed() {
            let container = if is_array {
                array_container(section, level)
            } else {
                object_container(section, level)
            };
            self.charge_container(section, container, frame);
        }
        if section == Section::NodeUnmodeledFields && level == 3 && frame.members != 1 {
            self.facts.unmodeled_not_plain = true;
        }
        self.depth = level;
        if level <= 1 {
            self.active_section = Section::Untyped;
        }
        if level == 0 {
            self.root_closed = true;
        }
    }

    fn charge_container(&mut self, section: Section, container: Container, frame: Frame) {
        let bytes = match container {
            Container::Inline => 0,
            Container::Tree { entry_bytes } => tree_heap_bytes(entry_bytes, frame.members),
            Container::Vec {
                compound,
                scalar,
                extra,
            } => {
                let elem_bytes = if frame.has_compound_child {
                    compound.max(scalar)
                } else {
                    scalar
                };
                let (bytes, old_bytes) = vec_heap_bytes(elem_bytes, frame.members);
                self.max_growth_overlap = self.max_growth_overlap.max(old_bytes);
                bytes.saturating_add(frame.members.saturating_mul(extra))
            }
        };
        self.charge_typed(section, bytes);
    }
}

pub(crate) fn scan_sidecar_slice(raw: &[u8]) -> SidecarScan {
    let mut scanner = SidecarScanner::new();
    scanner.push(raw);
    scanner.finish()
}

/// Upper bound in bytes for the heap that parsing `raw` as a preservation sidecar needs, excluding `raw`.
pub fn estimate_sidecar_json_parse_peak_bytes(raw: &[u8]) -> u64 {
    scan_sidecar_slice(raw).slice_peak_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{NodeId, PreservedFigData};

    fn assert_typed_bound(preserved: &PreservedFigData) {
        for json in [
            serde_json::to_vec(preserved).unwrap(),
            serde_json::to_vec_pretty(preserved).unwrap(),
        ] {
            let parsed: PreservedFigData = serde_json::from_slice(&json).unwrap();
            let retained = parsed.estimated_heap_bytes() as u64;
            let scan = scan_sidecar_slice(&json);
            assert!(!scan.facts.needs_legacy_parse(), "{:?}", scan.facts);
            assert!(
                scan.slice_peak_bytes() >= retained,
                "slice bound {} < retained {retained}",
                scan.slice_peak_bytes()
            );
            assert!(scan.reader_peak_bytes() >= scan.slice_peak_bytes());
            // Breaking the root closer prices the same tokens at `PropertyValue` rates.
            let untyped = scan_sidecar_slice(&json[..json.len() - 1]).slice_peak_bytes();
            assert!(scan.slice_peak_bytes() * 3 / 2 < untyped);
        }
    }

    fn plugin_heavy() -> PreservedFigData {
        let mut preserved = PreservedFigData::default();
        for i in 0..2_000u32 {
            let records = (0..=i % 6)
                .map(|n| PluginDataRecord {
                    plugin_id: "1234567890".to_owned(),
                    key: format!("key-{n}"),
                    value: "v".repeat((i % 40) as usize),
                })
                .collect();
            preserved.plugin_data.insert(WireGuid::new(1, i), records);
        }
        for i in 0..300u32 {
            let entries = BTreeMap::from([("k".to_owned(), "v".to_owned())]);
            preserved.shared_plugin_data.insert(
                WireGuid::new(2, i),
                BTreeMap::from([("ns".to_owned(), entries)]),
            );
        }
        preserved
    }

    #[test]
    fn typed_bound_covers_plugin_data_heap() {
        assert_typed_bound(&plugin_heavy());
    }

    #[test]
    fn typed_bound_covers_baseline_digest_heap() {
        let mut preserved = PreservedFigData::default();
        for i in 0..5_000u32 {
            let digest = "d".repeat(64);
            preserved
                .baseline_node_digests
                .insert(NodeId::new(format!("1:{i}")), digest.clone());
            for map in [
                &mut preserved.baseline_collection_digests,
                &mut preserved.baseline_variable_digests,
                &mut preserved.baseline_style_digests,
                &mut preserved.asset_wire_to_sha256,
                &mut preserved.image_thumbnails,
            ] {
                map.insert(format!("name {i}"), digest.clone());
            }
        }
        assert_typed_bound(&preserved);
    }

    #[test]
    fn vec_bound_follows_std_growth() {
        assert_eq!(vec_heap_bytes(24, 0), (0, 0));
        for len in [1usize, 3, 4, 5, 8, 9, 1_000] {
            let mut bytes: Vec<u8> = Vec::new();
            let mut words: Vec<u64> = Vec::new();
            for _ in 0..len {
                bytes.push(0);
                words.push(0);
            }
            let bound = |elem: usize| vec_heap_bytes(elem, len as u64).0;
            assert!(bound(1) >= bytes.capacity() as u64, "u8 x {len}");
            assert!(bound(8) >= (words.capacity() * 8) as u64, "u64 x {len}");
        }
    }

    #[test]
    fn reader_bound_adds_scratch_for_the_longest_string() {
        let json = format!(r#"{{"schema_blob":"{}"}}"#, "A".repeat(100_000));
        let scan = scan_sidecar_slice(json.as_bytes());
        assert_eq!(
            scan.reader_peak_bytes() - scan.slice_peak_bytes(),
            131_072 + 65_536
        );
    }

    #[test]
    fn chunk_boundaries_do_not_change_the_result() {
        let cases: Vec<Vec<u8>> = vec![
            serde_json::to_vec_pretty(&plugin_heavy()).unwrap(),
            br#"{"plugin_data":{"1:2":[{"plugin_id":"p","key":"k","value":"a\"b\\"}]}}"#.to_vec(),
            br#"{"\u0072aw_node_changes":{"1:2":{"a":[1,{"b":[]}]}},"blobs":{}}"#.to_vec(),
            br#"{"derived_text":{"1:2":{"raw_json":[1,2,3],"truncation_start_index":4}}}"#.to_vec(),
            br#"{"derived_symbol_text":{"a/b":{"glyphs":[{"commands_blob":1}]}}}"#.to_vec(),
            br#"{"node_unmodeled_fields":{"1:2":{"a":{"kiwi_bytes":"AQ=="},"b":7}}}"#.to_vec(),
            br#"{"mode_order":{"m":["a"]}BROKEN"#.to_vec(),
            br#"{"mode_order":{"m":["unterminated \"#.to_vec(),
            b"  [0, 1, 2, 3]  ".to_vec(),
            b"!!!!".to_vec(),
            Vec::new(),
        ];
        for json in &cases {
            let whole = scan_sidecar_slice(json);
            for chunk_len in [1, 2, 3, 7, 4096] {
                let mut scanner = SidecarScanner::new();
                for chunk in json.chunks(chunk_len) {
                    scanner.push(chunk);
                }
                assert_eq!(
                    scanner.finish(),
                    whole,
                    "chunk_len={chunk_len} json={:?}",
                    String::from_utf8_lossy(&json[..json.len().min(80)])
                );
            }
        }
    }

    #[test]
    fn only_structural_legacy_shapes_need_the_legacy_parse() {
        let modern = [
            r#"{"plugin_data":{"1:2":[{"plugin_id":"p","key":"blobs","value":"\"raw_json\""}]}}"#,
            r#"{"plugin_data":{},"mode_order":{"a\"b":["raw_node_changes"]}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a\"b":{"kiwi_bytes":"AQ=="}}}}"#,
            r#"{"derived_text":{"1:2":{"glyph_blobs":[1],"truncation_start_index":3}}}"#,
            r#"{"asset_wire_to_sha256":{"raw_node_changes":"blobs"}}"#,
        ];
        for json in modern {
            let facts = scan_sidecar_slice(json.as_bytes()).facts;
            assert!(!facts.needs_legacy_parse(), "{json}: {facts:?}");
        }
        let legacy = [
            r#"{"raw_node_changes":{}}"#,
            r#"{"blobs":{}}"#,
            r#"{"\u0062lobs":{}}"#,
            r#"{"derived_text":{"1:2":{"raw_json":null}}}"#,
            r#"{"derived_text":{"1:2":{"raw\u005fjson":null}}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a":1}}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a":{}}}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a":{"kiwi_bytes":[1]}}}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a":{"kiwi_bytes":"AQ==","b":1}}}}"#,
            r#"{"node_unmodeled_fields":{"1:2":{"a":{"x":"AQ=="}}}}"#,
            r#"{"mode_order":{}"#,
        ];
        for json in legacy {
            let facts = scan_sidecar_slice(json.as_bytes()).facts;
            assert!(facts.needs_legacy_parse(), "{json}: {facts:?}");
        }
    }

    #[test]
    fn malformed_input_is_charged_at_least_its_own_length() {
        for json in [vec![b'!'; 4096], vec![b' '; 4096], b"{".repeat(4096)] {
            let scan = scan_sidecar_slice(&json);
            assert!(scan.facts.malformed);
            assert!(scan.slice_peak_bytes() >= 4096);
        }
    }
}
