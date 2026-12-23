//! Walks a Kiwi message as a stream, holding only the record or blob being read.
use std::io::{ErrorKind, Read};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{WireBlobSlice, WireByteRange};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, MAX_KIWI_ARRAY_LEN, SchemaIndex, SchemaView, skip_field,
};
use crate::kiwi::stream::{scan_blob_entry, scan_node_change_meta};
use crate::kiwi::wire::ByteReader;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::RecordSink;

/// The window grows to hold one record or blob, but never beyond this.
pub(crate) const MAX_SCAN_WINDOW_BYTES: usize = 16 * 1024 * 1024;
const INITIAL_SCAN_WINDOW_BYTES: usize = 256 * 1024;

/// What one walk went past; two walks over the same message must agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanTotals {
    pub(crate) records: u32,
    pub(crate) blobs: u32,
    pub(crate) message_bytes: u32,
}

/// Feeds every record and blob of the decompressed `message` to `sink`, in message order.
///
/// Enforces `max_kiwi_scan_bytes` as `MAX_KIWI_DECOMPRESSED_BYTES` and `max_kiwi_scan_records` as
/// `MAX_NODE_CHANGES`. The window is charged to `budget` and holds one record or blob of at most
/// [`MAX_SCAN_WINDOW_BYTES`]. A message without `nodeChanges`, a truncated one and trailing bytes are errors.
pub(crate) fn scan_message_records<R: Read>(
    message: R,
    schema: &KiwiSchema,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
    sink: &mut impl RecordSink,
) -> DesignResult<ScanTotals> {
    let _index_reservation = budget.try_reserve(SchemaIndex::estimated_bytes(schema))?;
    let index = &SchemaIndex::new(schema);
    let msg_def = index.def_named("Message")?;
    if index.kiwi_def(msg_def).kind != KiwiDefKind::Message {
        return Err(codec("Kiwi `Message` must be a message"));
    }
    let mut window = ScanWindow::new(message, limits.max_kiwi_scan_bytes, budget)?;
    let (mut records, mut blobs) = (0_u32, 0_u32);
    let mut has_node_changes_field = false;
    let mut min_message_bytes = 0_usize;

    loop {
        let field_id = window.take(|r| r.read_var_uint())?;
        if field_id == 0 {
            break;
        }
        let view_field = index.field_by_id(msg_def, field_id).ok_or_else(|| {
            codec(format!(
                "unknown Kiwi field id {field_id} on message `Message`"
            ))
        })?;
        let field = index.kiwi_field(view_field);
        if field.name == "nodeChanges" && field.is_array {
            has_node_changes_field = true;
            let nc_def = element_def(index, view_field)?;
            let len = window.take(|r| r.read_var_uint())?;
            check_count(
                "MAX_NODE_CHANGES",
                records,
                len,
                limits.max_kiwi_scan_records,
            )?;
            min_message_bytes = min_message_bytes.max(window.offset().saturating_add(len as usize));
            for _ in 0..len {
                let (_, size) = window.parse(|r| scan_node_change_meta(index, nc_def, None, r))?;
                let range = window.absolute(WireByteRange::new(0, to_offset(size)?))?;
                sink.push_record(window.unread(size), range, records)?;
                window.advance(size);
                records += 1;
            }
        } else if field.name == "blobs" && field.is_array {
            let blob_def = element_def(index, view_field)?;
            let len = window.take(|r| r.read_var_uint())?;
            // Counted over all `blobs` fields, since repeated fields of empty structs cost no bytes.
            check_count("MAX_KIWI_ARRAY_LEN", blobs, len, MAX_KIWI_ARRAY_LEN)?;
            let def = index.kiwi_def(blob_def);
            if !(def.kind == KiwiDefKind::Struct && def.fields.is_empty()) {
                min_message_bytes =
                    min_message_bytes.max(window.offset().saturating_add(len as usize));
            }
            for _ in 0..len {
                let (relative, size) = window.parse(|r| scan_blob_entry(index, blob_def, r))?;
                let payload = relative
                    .payload_range
                    .as_range()
                    .and_then(|range| window.unread(size).get(range))
                    .ok_or_else(|| codec("Kiwi blob payload lies outside its entry"))?;
                let slice = WireBlobSlice {
                    entry_range: window.absolute(relative.entry_range)?,
                    payload_range: window.absolute(relative.payload_range)?,
                };
                sink.push_blob(payload, slice, blobs)?;
                window.advance(size);
                blobs += 1;
            }
        } else {
            window.take(|r| skip_field(index, view_field, r, 0))?;
        }
    }

    let message_bytes = window.finish()?;
    // Elements that take no bytes never run out, so their declared length is checked here.
    if min_message_bytes > message_bytes as usize {
        return Err(codec(format!(
            "truncated Kiwi `Message`: an array length needs {min_message_bytes} bytes, got {message_bytes}"
        )));
    }
    if !has_node_changes_field {
        return Err(codec("Kiwi Message missing `nodeChanges` field"));
    }
    Ok(ScanTotals {
        records,
        blobs,
        message_bytes,
    })
}

fn codec(msg: impl Into<String>) -> DesignError {
    DesignError::Codec(msg.into())
}

fn to_offset(bytes: usize) -> DesignResult<u32> {
    u32::try_from(bytes).map_err(|_| codec("Kiwi message exceeds u32::MAX"))
}

/// Also keeps `have + len` within `u32`, so the caller may count up to it.
fn check_count(limit: &'static str, have: u32, len: u32, max: usize) -> DesignResult<()> {
    let actual = u64::from(have) + u64::from(len);
    let max = (max as u64).min(u64::from(u32::MAX));
    if actual > max {
        return Err(DesignError::LimitExceeded { limit, actual, max });
    }
    Ok(())
}

fn element_def<'s, V: SchemaView<'s>>(view: V, view_field: V::Field) -> DesignResult<V::Def> {
    let field = view.kiwi_field(view_field);
    let Some(KiwiFieldType::Named(name)) = field.field_type.as_ref() else {
        return Err(codec(format!("`{}` not named", field.name)));
    };
    view.target(view_field, name)
}

/// The part of the stream in memory: `buf[pos..end]` is read but not yet consumed.
struct ScanWindow<'b, R> {
    source: R,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    /// Offset of `buf[0]` in the message.
    base: usize,
    eof: bool,
    max_bytes: usize,
    budget: &'b RequestMemoryBudget,
    _reservation: MemoryReservation,
}

impl<'b, R: Read> ScanWindow<'b, R> {
    fn new(source: R, max_bytes: usize, budget: &'b RequestMemoryBudget) -> DesignResult<Self> {
        let reservation = budget.try_reserve(INITIAL_SCAN_WINDOW_BYTES)?;
        Ok(Self {
            source,
            buf: vec![0; INITIAL_SCAN_WINDOW_BYTES],
            pos: 0,
            end: 0,
            base: 0,
            eof: false,
            max_bytes,
            budget,
            _reservation: reservation,
        })
    }

    /// Offset of the next unread byte in the message.
    fn offset(&self) -> usize {
        self.base + self.pos
    }

    fn total_read(&self) -> usize {
        self.base + self.end
    }

    fn unread(&self, len: usize) -> &[u8] {
        &self.buf[self.pos..self.pos + len]
    }

    fn advance(&mut self, len: usize) {
        self.pos += len;
    }

    /// Moves a range relative to the next unread byte to its place in the message.
    fn absolute(&self, relative: WireByteRange) -> DesignResult<WireByteRange> {
        let start = to_offset(self.offset())?
            .checked_add(relative.offset)
            .ok_or_else(|| codec("Kiwi message exceeds u32::MAX"))?;
        Ok(WireByteRange::new(start, relative.len))
    }

    /// Returns the value and size of an item without consuming it; retries, as truncated and malformed look the same.
    fn parse<T>(
        &mut self,
        mut read: impl FnMut(&mut ByteReader<'_>) -> DesignResult<T>,
    ) -> DesignResult<(T, usize)> {
        loop {
            let mut reader = ByteReader::new(&self.buf[self.pos..self.end]);
            match read(&mut reader) {
                Ok(value) => return Ok((value, reader.offset())),
                Err(DesignError::Codec(cause)) if !self.eof => self.refill(&cause)?,
                Err(err) => return Err(err),
            }
        }
    }

    fn take<T>(
        &mut self,
        read: impl FnMut(&mut ByteReader<'_>) -> DesignResult<T>,
    ) -> DesignResult<T> {
        let (value, size) = self.parse(read)?;
        self.advance(size);
        Ok(value)
    }

    fn refill(&mut self, cause: &str) -> DesignResult<()> {
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.end, 0);
            self.base += self.pos;
            self.end -= self.pos;
            self.pos = 0;
        } else if self.end == self.buf.len() {
            self.grow(cause)?;
        }
        self.fill()
    }

    fn grow(&mut self, cause: &str) -> DesignResult<()> {
        if self.buf.len() >= MAX_SCAN_WINDOW_BYTES {
            return Err(codec(format!(
                "cannot read the Kiwi message at offset {} within the {MAX_SCAN_WINDOW_BYTES}-byte scan window: {cause}",
                self.offset()
            )));
        }
        let size = (self.buf.len() * 2).min(MAX_SCAN_WINDOW_BYTES);
        let reservation = self.budget.try_reserve(size)?;
        let mut buf = vec![0; size];
        buf[..self.end].copy_from_slice(&self.buf[..self.end]);
        self.buf = buf;
        self._reservation = reservation;
        Ok(())
    }

    /// Reads until the window is full or the source ends, and at most one byte past `max_bytes`.
    fn fill(&mut self) -> DesignResult<()> {
        while !self.eof && self.end < self.buf.len() {
            let allowed = self.max_bytes.saturating_add(1) - self.total_read();
            let stop = self.buf.len().min(self.end.saturating_add(allowed));
            match self.source.read(&mut self.buf[self.end..stop]) {
                Ok(0) => self.eof = true,
                Ok(read_n) => {
                    self.end += read_n;
                    let total = self.total_read();
                    if total > self.max_bytes {
                        return Err(DesignError::LimitExceeded {
                            limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                            actual: total as u64,
                            max: self.max_bytes as u64,
                        });
                    }
                    to_offset(total)?;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) => return Err(design_from_io(err)),
            }
        }
        Ok(())
    }

    /// Reads the source to its end, so that it can run its final checks, and returns the message length.
    fn finish(mut self) -> DesignResult<u32> {
        let message_bytes = self.offset();
        while !self.eof {
            self.base += self.end;
            self.pos = 0;
            self.end = 0;
            self.fill()?;
        }
        let trailing = self.total_read() - message_bytes;
        if trailing != 0 {
            return Err(codec(format!(
                "trailing {trailing} bytes after Kiwi `Message`"
            )));
        }
        to_offset(message_bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;

    use super::*;
    use crate::fs_section::io_from_design;
    use crate::kiwi::schema_table::{KiwiDef, KiwiField};
    use crate::kiwi::stream::scan_message_wire;
    use crate::kiwi::wire::ByteWriter;

    const KIND: u32 = 1;
    const NODE_CHANGES: u32 = 2;
    const BLOBS: u32 = 3;
    const NOTE: u32 = 4;

    fn field(name: &str, field_type: KiwiFieldType, is_array: bool, value: u32) -> KiwiField {
        KiwiField {
            name: name.to_owned(),
            field_type: Some(field_type),
            is_array,
            value,
        }
    }

    fn def(name: &str, kind: KiwiDefKind, fields: Vec<KiwiField>) -> KiwiDef {
        let positions = || fields.iter().enumerate();
        KiwiDef {
            name: name.to_owned(),
            kind,
            fields_by_id: positions().map(|(i, f)| (f.value, i)).collect(),
            fields_by_name: positions().map(|(i, f)| (f.name.clone(), i)).collect(),
            enum_by_value: BTreeMap::new(),
            enum_by_name: BTreeMap::new(),
            fields,
        }
    }

    fn named(name: &str) -> KiwiFieldType {
        KiwiFieldType::Named(name.to_owned())
    }

    fn schema_with(node_change: KiwiDef, blob: KiwiDef) -> KiwiSchema {
        let guid = vec![
            field("sessionID", KiwiFieldType::Uint, false, 1),
            field("localID", KiwiFieldType::Uint, false, 2),
        ];
        let message = vec![
            field("kind", KiwiFieldType::Uint, false, KIND),
            field("nodeChanges", named("NodeChange"), true, NODE_CHANGES),
            field("blobs", named("Blob"), true, BLOBS),
            field("note", KiwiFieldType::String, false, NOTE),
        ];
        let defs = vec![
            def("GUID", KiwiDefKind::Struct, guid),
            node_change,
            blob,
            def("Message", KiwiDefKind::Message, message),
        ];
        let names = defs.iter().enumerate();
        KiwiSchema {
            defs_by_name: names.map(|(i, d)| (d.name.clone(), i)).collect(),
            defs,
        }
    }

    fn schema() -> KiwiSchema {
        let node_change = vec![
            field("guid", named("GUID"), false, 1),
            field("name", KiwiFieldType::String, false, 2),
            field("data", KiwiFieldType::Byte, true, 3),
        ];
        let blob = vec![field("bytes", KiwiFieldType::Byte, true, 1)];
        schema_with(
            def("NodeChange", KiwiDefKind::Message, node_change),
            def("Blob", KiwiDefKind::Message, blob),
        )
    }

    fn zero_size_schema() -> KiwiSchema {
        schema_with(
            def("NodeChange", KiwiDefKind::Struct, Vec::new()),
            def("Blob", KiwiDefKind::Struct, Vec::new()),
        )
    }

    fn record(local_id: u32, data: &[u8]) -> Vec<u8> {
        let mut w = ByteWriter::new();
        for value in [1, 7, local_id, 2] {
            w.write_var_uint(value);
        }
        w.write_string("node").unwrap();
        w.write_var_uint(3);
        w.write_byte_array(data).unwrap();
        w.write_var_uint(0);
        w.into_vec()
    }

    fn blob(payload: &[u8]) -> Vec<u8> {
        let mut w = ByteWriter::new();
        w.write_var_uint(1);
        w.write_byte_array(payload).unwrap();
        w.write_var_uint(0);
        w.into_vec()
    }

    fn array(id: u32, len: usize, items: &[Vec<u8>]) -> Vec<u8> {
        let mut w = ByteWriter::new();
        w.write_var_uint(id);
        w.write_var_uint(len as u32);
        w.write_raw_bytes(&items.concat());
        w.into_vec()
    }

    fn records(items: &[Vec<u8>]) -> Vec<u8> {
        array(NODE_CHANGES, items.len(), items)
    }

    fn blobs(items: &[Vec<u8>]) -> Vec<u8> {
        array(BLOBS, items.len(), items)
    }

    fn note(text: &str) -> Vec<u8> {
        let mut w = ByteWriter::new();
        w.write_var_uint(NOTE);
        w.write_string(text).unwrap();
        w.into_vec()
    }

    fn message(fields: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = fields.concat();
        bytes.push(0);
        bytes
    }

    /// Repeated fields in mixed order, with an entry that has no `bytes`.
    fn small_message() -> Vec<u8> {
        message(&[
            vec![KIND as u8, 9],
            blobs(&[blob(b"first"), vec![0]]),
            records(&[record(1, b"abc"), record(300, b"")]),
            note("between"),
            records(&[record(2, b"z")]),
            blobs(&[blob(b"")]),
        ])
    }

    #[derive(Debug, Default, PartialEq)]
    struct Seen {
        records: Vec<(Vec<u8>, WireByteRange, u32)>,
        blobs: Vec<(Vec<u8>, WireBlobSlice, u32)>,
    }

    impl RecordSink for Seen {
        fn push_record(
            &mut self,
            bytes: &[u8],
            range: WireByteRange,
            record_order: u32,
        ) -> DesignResult<()> {
            self.records.push((bytes.to_vec(), range, record_order));
            Ok(())
        }

        fn push_blob(
            &mut self,
            payload: &[u8],
            slice: WireBlobSlice,
            index: u32,
        ) -> DesignResult<()> {
            self.blobs.push((payload.to_vec(), slice, index));
            Ok(())
        }
    }

    /// Yields 1 to 7 bytes per read, with interruptions.
    struct Trickle<'a> {
        data: &'a [u8],
        calls: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls.is_multiple_of(5) {
                return Err(ErrorKind::Interrupted.into());
            }
            let n = (self.calls % 7 + 1).min(self.data.len()).min(out.len());
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io_from_design(DesignError::NotFound("source".to_owned())))
        }
    }

    struct Scan {
        result: DesignResult<ScanTotals>,
        seen: Seen,
        peak: usize,
    }

    fn scan_with(source: impl Read, schema: &KiwiSchema, limits: &DesignLimits) -> Scan {
        let budget = RequestMemoryBudget::default();
        let mut seen = Seen::default();
        let result = scan_message_records(source, schema, limits, &budget, &mut seen);
        assert_eq!(budget.current_bytes(), 0);
        Scan {
            result,
            seen,
            peak: budget.peak_bytes(),
        }
    }

    fn scan(source: impl Read) -> Scan {
        scan_with(source, &schema(), &DesignLimits::default())
    }

    fn whole_slice_scan(schema: &KiwiSchema, bytes: &[u8]) -> DesignResult<Seen> {
        let budget = RequestMemoryBudget::default();
        let wire = scan_message_wire(schema, bytes, &budget, &DesignLimits::default())?;
        let at = |range: WireByteRange| bytes[range.as_range().unwrap()].to_vec();
        let nodes = wire.node_slices.values().flatten();
        let mut records: Vec<_> = nodes
            .map(|node| (at(node.range), node.range, node.record_order))
            .collect();
        records.sort_by_key(|&(_, _, order)| order);
        let slices = (0_u32..).zip(&wire.blob_slices);
        let blobs = slices.map(|(i, slice)| (at(slice.payload_range), *slice, i));
        Ok(Seen {
            blobs: blobs.collect(),
            records,
        })
    }

    fn assert_same_as_whole_slice(scan: Scan, bytes: &[u8]) {
        let expected = whole_slice_scan(&schema(), bytes).unwrap();
        let totals = ScanTotals {
            records: expected.records.len() as u32,
            blobs: expected.blobs.len() as u32,
            message_bytes: bytes.len() as u32,
        };
        assert_eq!(scan.result.unwrap(), totals);
        assert!(scan.seen == expected, "records or blobs differ");
    }

    fn assert_limit(result: DesignResult<ScanTotals>, name: &str, actual: usize, max: usize) {
        match result {
            Err(DesignError::LimitExceeded {
                limit,
                actual: got,
                max: cap,
            }) => assert_eq!((limit, got, cap), (name, actual as u64, max as u64)),
            other => panic!("expected {name}, got {other:?}"),
        }
    }

    fn codec_text(result: DesignResult<ScanTotals>) -> String {
        match result {
            Err(DesignError::Codec(text)) => text,
            other => panic!("expected a codec error, got {other:?}"),
        }
    }

    fn index_bytes() -> usize {
        SchemaIndex::estimated_bytes(&schema())
    }

    #[test]
    fn short_reads_give_the_same_walk_as_the_whole_slice() {
        let small = small_message();
        assert_same_as_whole_slice(scan(&small[..]), &small);
        let source = Trickle {
            data: &small,
            calls: 0,
        };
        assert_same_as_whole_slice(scan(source), &small);

        let many: Vec<_> = (0..700).map(|i| record(i, &[i as u8; 1_000])).collect();
        let long = message(&[
            records(&many),
            blobs(&[blob(&[5; 900])]),
            records(&many[..3]),
        ]);
        assert!(long.len() > 2 * INITIAL_SCAN_WINDOW_BYTES);
        let source = Trickle {
            data: &long,
            calls: 0,
        };
        let scanned = scan(source);
        assert_eq!(scanned.peak, index_bytes() + INITIAL_SCAN_WINDOW_BYTES);
        assert_same_as_whole_slice(scanned, &long);
    }

    #[test]
    fn the_window_grows_for_a_large_record_and_blob() {
        let bytes = message(&[
            records(&[record(1, &[3; 700_000]), record(2, b"after")]),
            blobs(&[blob(&[4; 900_000])]),
        ]);
        let scanned = scan(&bytes[..]);
        // 512 KiB and 1 MiB are both live during the last growth.
        assert_eq!(scanned.peak, index_bytes() + 6 * INITIAL_SCAN_WINDOW_BYTES);
        assert_same_as_whole_slice(scanned, &bytes);
    }

    #[test]
    fn a_blob_larger_than_the_window_cap_is_refused() {
        let payload = vec![7; MAX_SCAN_WINDOW_BYTES + 1];
        let bytes = message(&[records(&[]), blobs(&[blob(&payload)])]);
        let scanned = scan(&bytes[..]);
        let text = codec_text(scanned.result);
        assert!(text.contains("at offset 4 within"), "{text}");
        assert!(text.contains("truncated Kiwi byte buffer"), "{text}");
        assert!(scanned.seen.blobs.is_empty());
        assert!(scanned.peak <= index_bytes() + MAX_SCAN_WINDOW_BYTES / 2 * 3);
    }

    #[test]
    fn a_message_cut_anywhere_is_an_error() {
        let bytes = small_message();
        for cut in 0..bytes.len() {
            assert!(whole_slice_scan(&schema(), &bytes[..cut]).is_err());
            codec_text(scan(&bytes[..cut]).result);
        }
    }

    #[test]
    fn endless_sources_stop_at_a_cap() {
        for byte in [0x81, NOTE as u8] {
            let scanned = scan(io::repeat(byte));
            let text = codec_text(scanned.result);
            assert!(text.contains("scan window"), "{text}");
            assert!(scanned.peak <= index_bytes() + MAX_SCAN_WINDOW_BYTES / 2 * 3);
        }
        let limits = DesignLimits {
            max_kiwi_scan_bytes: 1 << 20,
            ..DesignLimits::default()
        };
        let scanned = scan_with(io::repeat(0), &schema(), &limits);
        assert_limit(
            scanned.result,
            "MAX_KIWI_DECOMPRESSED_BYTES",
            (1 << 20) + 1,
            1 << 20,
        );
    }

    #[test]
    fn the_byte_cap_is_exact() {
        let bytes = small_message();
        let capped = |max_kiwi_scan_bytes| {
            let limits = DesignLimits {
                max_kiwi_scan_bytes,
                ..DesignLimits::default()
            };
            scan_with(&bytes[..], &schema(), &limits).result
        };
        assert!(capped(bytes.len()).is_ok());
        // `actual` is what was read, so it never passes the cap by more than one byte.
        for cap in [bytes.len() - 1, bytes.len() - 9] {
            assert_limit(capped(cap), "MAX_KIWI_DECOMPRESSED_BYTES", cap + 1, cap);
        }
    }

    #[test]
    fn the_record_cap_counts_all_fields_and_fails_before_a_push() {
        let bytes = small_message();
        for (cap, declared, pushed) in [(2, 3, 2), (1, 2, 0)] {
            let limits = DesignLimits {
                max_kiwi_scan_records: cap,
                ..DesignLimits::default()
            };
            let scanned = scan_with(&bytes[..], &schema(), &limits);
            assert_limit(scanned.result, "MAX_NODE_CHANGES", declared, cap);
            assert_eq!(scanned.seen.records.len(), pushed);
        }
    }

    #[test]
    fn the_blob_cap_counts_all_fields() {
        let bytes = message(&[
            records(&[]),
            array(BLOBS, 1, &[]),
            array(BLOBS, MAX_KIWI_ARRAY_LEN, &[]),
        ]);
        let scanned = scan_with(&bytes[..], &zero_size_schema(), &DesignLimits::default());
        assert_limit(
            scanned.result,
            "MAX_KIWI_ARRAY_LEN",
            MAX_KIWI_ARRAY_LEN + 1,
            MAX_KIWI_ARRAY_LEN,
        );
        assert_eq!(scanned.seen.blobs.len(), 1);
    }

    #[test]
    fn lengths_of_zero_size_elements_are_checked_like_on_a_slice() {
        let schema = zero_size_schema();
        for (records, blobs, accepted) in [(0, 0, true), (3, 5, true), (4, 5, false)] {
            let bytes = message(&[array(NODE_CHANGES, records, &[]), array(BLOBS, blobs, &[])]);
            let scanned = scan_with(&bytes[..], &schema, &DesignLimits::default());
            let expected = whole_slice_scan(&schema, &bytes);
            assert_eq!(expected.is_ok(), accepted);
            assert_eq!(scanned.result.is_ok(), accepted);
            if let Ok(expected) = expected {
                assert_eq!(scanned.seen, expected);
            }
        }
    }

    #[test]
    fn malformed_messages_fail_like_on_a_slice() {
        let mut trailing = small_message();
        trailing.extend([1, 2, 3]);
        let unknown_field = vec![99, 0];
        for (bytes, reason) in [
            (trailing, "trailing 3 bytes after Kiwi `Message`"),
            (
                unknown_field,
                "unknown Kiwi field id 99 on message `Message`",
            ),
        ] {
            let expected = whole_slice_scan(&schema(), &bytes).unwrap_err();
            assert_eq!(expected.to_string(), codec(reason).to_string());
            assert_eq!(codec_text(scan(&bytes[..]).result), reason);
        }
        let without_nodes = message(&[note("only")]);
        assert_eq!(
            codec_text(scan(&without_nodes[..]).result),
            "Kiwi Message missing `nodeChanges` field"
        );
    }

    #[test]
    fn source_errors_come_back_unwrapped() {
        let bytes = small_message();
        for cut in [0, 5, bytes.len()] {
            let scanned = scan((&bytes[..cut]).chain(Broken));
            assert!(matches!(
                scanned.result,
                Err(DesignError::NotFound(what)) if what == "source"
            ));
        }
    }

    #[test]
    fn a_message_that_exactly_fills_the_window_is_still_read_to_the_end() {
        let with_data = |len| message(&[records(&[record(1, &vec![6; len])])]);
        let half = INITIAL_SCAN_WINDOW_BYTES / 2;
        let framing = with_data(half).len() - half;
        let bytes = with_data(INITIAL_SCAN_WINDOW_BYTES - framing);
        assert_eq!(bytes.len(), INITIAL_SCAN_WINDOW_BYTES);

        assert_same_as_whole_slice(scan(&bytes[..]), &bytes);
        let scanned = scan((&bytes[..]).chain(Broken));
        assert!(matches!(scanned.result, Err(DesignError::NotFound(_))));
        assert_eq!(scanned.seen.records.len(), 1);
        let text = codec_text(scan((&bytes[..]).chain(&[1_u8][..])).result);
        assert_eq!(text, "trailing 1 bytes after Kiwi `Message`");
    }

    #[test]
    fn sink_errors_stop_the_walk() {
        struct Refusing(u32);
        impl RecordSink for Refusing {
            fn push_record(&mut self, _: &[u8], _: WireByteRange, _: u32) -> DesignResult<()> {
                self.0 += 1;
                Err(codec("refused"))
            }

            fn push_blob(&mut self, _: &[u8], _: WireBlobSlice, _: u32) -> DesignResult<()> {
                Ok(())
            }
        }
        let budget = RequestMemoryBudget::default();
        let mut sink = Refusing(0);
        let result = scan_message_records(
            &small_message()[..],
            &schema(),
            &DesignLimits::default(),
            &budget,
            &mut sink,
        );
        assert_eq!((codec_text(result).as_str(), sink.0), ("refused", 1));
        assert_eq!(budget.current_bytes(), 0);
    }
}
