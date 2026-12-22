//! ZIP record encoding, and an archive writer that streams entries to a `dyn Write`.

use std::io::{ErrorKind, Read, Write};

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::{STREAM_CHUNK_BYTES, design_from_io};
use crate::ir::AssetStream;
use crate::kiwi::wire::compress::compress_raw_deflate_into_reservation;
use crate::kiwi::wire::zip_dir::{
    CENTRAL_DIR_LIMIT, ENTRY_EXPANSION_LIMIT, budgeted_vec, expansion_limit, max_directory_bytes,
    require_within,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::{
    FIXED_DOS_DATE, FIXED_DOS_TIME, ZIP_CENTRAL_DIR_SIG, ZIP_EOCD_BYTES, ZIP_EOCD_SIG,
    ZIP_FLAG_UTF8, ZIP_LOCAL_HEADER_SIG, ZIP_METHOD_DEFLATE, ZIP_METHOD_STORE, ZIP_VERSION_20,
    codec_err, validate_zip_entry_name,
};

const ZIP_VERSION_45: u16 = 45;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_BYTES: usize = 56;
const ZIP64_LOCATOR_BYTES: usize = 20;
/// The record size field excludes its own signature and size fields.
const ZIP64_EOCD_COUNTED_BYTES: u64 = 44;

const LOCAL_HEADER_BYTES: usize = 30;
const CENTRAL_HEADER_BYTES: usize = 46;
const ZIP64_EXTRA_HEADER_BYTES: usize = 4;

const U16_SENTINEL: u64 = u16::MAX as u64;
const U32_SENTINEL: u64 = u32::MAX as u64;

fn short_u16(value: u64) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Values that do not fit become the sentinel that announces a Zip64 value.
fn short_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn push_zip64_extra(out: &mut Vec<u8>, values: impl Iterator<Item = u64>, extra_len: usize) {
    if extra_len == 0 {
        return;
    }
    out.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
    out.extend_from_slice(&((extra_len - ZIP64_EXTRA_HEADER_BYTES) as u16).to_le_bytes());
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

/// Fields of one entry's local and central headers.
pub(super) struct EntryRecord<'a> {
    pub(super) name: &'a str,
    pub(super) method: u16,
    pub(super) crc32: u32,
    pub(super) compressed_size: u64,
    pub(super) uncompressed_size: u64,
    pub(super) local_offset: u64,
}

impl EntryRecord<'_> {
    fn central_zip64_values(&self) -> impl Iterator<Item = u64> {
        [
            self.uncompressed_size,
            self.compressed_size,
            self.local_offset,
        ]
        .into_iter()
        .filter(|&value| value >= U32_SENTINEL)
    }

    fn central_extra_len(&self) -> usize {
        match self.central_zip64_values().count() {
            0 => 0,
            count => ZIP64_EXTRA_HEADER_BYTES + 8 * count,
        }
    }

    /// A local Zip64 field must hold both sizes, even when only one is large.
    fn local_extra_len(&self) -> usize {
        if self.compressed_size.max(self.uncompressed_size) >= U32_SENTINEL {
            ZIP64_EXTRA_HEADER_BYTES + 16
        } else {
            0
        }
    }

    pub(super) fn local_header_len(&self) -> usize {
        LOCAL_HEADER_BYTES + self.name.len() + self.local_extra_len()
    }

    pub(super) fn central_header_len(&self) -> usize {
        CENTRAL_HEADER_BYTES + self.name.len() + self.central_extra_len()
    }

    fn version(&self) -> u16 {
        if self.central_extra_len() == 0 {
            ZIP_VERSION_20
        } else {
            ZIP_VERSION_45
        }
    }

    fn push_shared_fields(&self, out: &mut Vec<u8>, sizes: [u32; 2], extra_len: usize) {
        let flags = if self.name.is_ascii() {
            0
        } else {
            ZIP_FLAG_UTF8
        };
        for value in [
            self.version(),
            flags,
            self.method,
            FIXED_DOS_TIME,
            FIXED_DOS_DATE,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for value in [self.crc32, sizes[0], sizes[1]] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&(self.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra_len as u16).to_le_bytes());
    }

    pub(super) fn push_local_header(&self, out: &mut Vec<u8>) {
        let extra_len = self.local_extra_len();
        let sizes = if extra_len == 0 {
            [
                short_u32(self.compressed_size),
                short_u32(self.uncompressed_size),
            ]
        } else {
            [u32::MAX; 2]
        };
        out.extend_from_slice(&ZIP_LOCAL_HEADER_SIG.to_le_bytes());
        self.push_shared_fields(out, sizes, extra_len);
        out.extend_from_slice(self.name.as_bytes());
        let values = [self.uncompressed_size, self.compressed_size];
        push_zip64_extra(out, values.into_iter(), extra_len);
    }

    pub(super) fn push_central_header(&self, out: &mut Vec<u8>) {
        let extra_len = self.central_extra_len();
        let sizes = [
            short_u32(self.compressed_size),
            short_u32(self.uncompressed_size),
        ];
        out.extend_from_slice(&ZIP_CENTRAL_DIR_SIG.to_le_bytes());
        out.extend_from_slice(&self.version().to_le_bytes());
        self.push_shared_fields(out, sizes, extra_len);
        out.extend_from_slice(&[0_u8; 10]);
        out.extend_from_slice(&short_u32(self.local_offset).to_le_bytes());
        out.extend_from_slice(self.name.as_bytes());
        push_zip64_extra(out, self.central_zip64_values(), extra_len);
    }
}

/// Records after the central directory: Zip64 end record and locator when needed, then the EOCD.
#[derive(Clone, Copy)]
pub(super) struct EndRecord {
    pub(super) entry_count: u64,
    pub(super) directory_size: u64,
    pub(super) directory_offset: u64,
}

impl EndRecord {
    fn needs_zip64(&self) -> bool {
        self.entry_count >= U16_SENTINEL
            || self.directory_size >= U32_SENTINEL
            || self.directory_offset >= U32_SENTINEL
    }

    pub(super) fn encoded_len(&self) -> usize {
        if self.needs_zip64() {
            ZIP64_EOCD_BYTES + ZIP64_LOCATOR_BYTES + ZIP_EOCD_BYTES
        } else {
            ZIP_EOCD_BYTES
        }
    }

    fn archive_len(&self) -> u64 {
        self.directory_offset
            .saturating_add(self.directory_size)
            .saturating_add(self.encoded_len() as u64)
    }

    pub(super) fn push(&self, out: &mut Vec<u8>) {
        if self.needs_zip64() {
            out.extend_from_slice(&ZIP64_EOCD_SIG.to_le_bytes());
            out.extend_from_slice(&ZIP64_EOCD_COUNTED_BYTES.to_le_bytes());
            out.extend_from_slice(&ZIP_VERSION_45.to_le_bytes());
            out.extend_from_slice(&ZIP_VERSION_45.to_le_bytes());
            out.extend_from_slice(&[0_u8; 8]);
            for value in [
                self.entry_count,
                self.entry_count,
                self.directory_size,
                self.directory_offset,
            ] {
                out.extend_from_slice(&value.to_le_bytes());
            }
            let zip64_offset = self.directory_offset + self.directory_size;
            out.extend_from_slice(&ZIP64_LOCATOR_SIG.to_le_bytes());
            out.extend_from_slice(&0_u32.to_le_bytes());
            out.extend_from_slice(&zip64_offset.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
        }
        let entry_count = short_u16(self.entry_count).to_le_bytes();
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&[0_u8; 4]);
        out.extend_from_slice(&entry_count);
        out.extend_from_slice(&entry_count);
        out.extend_from_slice(&short_u32(self.directory_size).to_le_bytes());
        out.extend_from_slice(&short_u32(self.directory_offset).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
    }
}

/// Feeds a whole stream to `sink`, requires its declared length, and returns length and CRC-32.
fn drain_stream(
    name: &str,
    stream: AssetStream<'_>,
    chunk: &mut [u8],
    mut sink: impl FnMut(&[u8]) -> DesignResult<()>,
) -> DesignResult<(u64, u32)> {
    let AssetStream {
        byte_len,
        mut reader,
    } = stream;
    let mut hasher = crc32fast::Hasher::new();
    let mut len = 0_u64;
    loop {
        let read = match reader.read(chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(design_from_io(err)),
        };
        len += read as u64;
        if len > byte_len {
            return Err(DesignError::Codec(format!(
                "content of ZIP entry `{name}` is longer than its declared {byte_len} bytes"
            )));
        }
        hasher.update(&chunk[..read]);
        sink(&chunk[..read])?;
    }
    if len != byte_len {
        return Err(DesignError::Codec(format!(
            "content of ZIP entry `{name}` ends after {len} of its declared {byte_len} bytes"
        )));
    }
    Ok((len, hasher.finalize()))
}

fn stream_chunk(
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let mut chunk = budgeted_vec(STREAM_CHUNK_BYTES, budget, reservation)?;
    chunk.resize(STREAM_CHUNK_BYTES, 0_u8);
    Ok(chunk)
}

/// Loads a stream of exactly its declared length into memory charged to `reservation`.
pub(crate) fn read_stream_budgeted(
    name: &str,
    stream: AssetStream<'_>,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let len = usize::try_from(stream.byte_len).map_err(|_| DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: stream.byte_len,
        max: budget.limit_bytes() as u64,
    })?;
    let mut bytes = budgeted_vec(len, budget, reservation)?;
    let mut chunk_reservation = budget.try_reserve(0)?;
    let mut chunk = stream_chunk(budget, &mut chunk_reservation)?;
    drain_stream(name, stream, &mut chunk, |part| {
        bytes.extend_from_slice(part);
        Ok(())
    })?;
    Ok(bytes)
}

/// An entry payload compressed in memory; owns the budget for its bytes.
pub(crate) struct DeflatedEntry {
    bytes: Vec<u8>,
    crc32: u32,
    uncompressed_size: u64,
    _reservation: MemoryReservation,
}

impl DeflatedEntry {
    /// Consumes `data` and its reservation, so the uncompressed buffer is freed on return.
    pub(crate) fn compress(
        data: Vec<u8>,
        data_reservation: MemoryReservation,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let mut reservation = budget.try_reserve(0)?;
        let bytes = compress_raw_deflate_into_reservation(&data, budget, &mut reservation)?;
        let entry = Self {
            bytes,
            crc32: crc32fast::hash(&data),
            uncompressed_size: data.len() as u64,
            _reservation: reservation,
        };
        drop(data);
        data_reservation.release();
        Ok(entry)
    }

    /// Applies the importer's deflate bomb rule for entries other than the canvas.
    pub(crate) fn require_importable_ratio(&self) -> DesignResult<()> {
        require_within(
            self.uncompressed_size,
            expansion_limit(self.bytes.len() as u64),
            ENTRY_EXPANSION_LIMIT,
        )
    }
}

struct HashingSink<'a> {
    out: &'a mut dyn Write,
    hasher: Sha256,
    written: u64,
}

impl HashingSink<'_> {
    fn write_all(&mut self, bytes: &[u8]) -> DesignResult<()> {
        self.out.write_all(bytes).map_err(design_from_io)?;
        self.hasher.update(bytes);
        self.written += bytes.len() as u64;
        Ok(())
    }
}

/// Writes entries in call order; the output equals `write_zip_archive` for the same sorted entries.
pub(crate) struct ZipStreamWriter<'a> {
    sink: HashingSink<'a>,
    budget: &'a RequestMemoryBudget,
    chunk: Vec<u8>,
    _chunk_reservation: MemoryReservation,
    directory: Vec<u8>,
    _directory_reservation: MemoryReservation,
    entry_count: u64,
    max_directory_bytes: u64,
    max_container_bytes: Option<u64>,
}

impl<'a> ZipStreamWriter<'a> {
    pub(crate) fn new(
        out: &'a mut dyn Write,
        budget: &'a RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let mut chunk_reservation = budget.try_reserve(0)?;
        let chunk = stream_chunk(budget, &mut chunk_reservation)?;
        Ok(Self {
            sink: HashingSink {
                out,
                hasher: Sha256::new(),
                written: 0,
            },
            budget,
            chunk,
            _chunk_reservation: chunk_reservation,
            directory: Vec::new(),
            _directory_reservation: budget.try_reserve(0)?,
            entry_count: 0,
            max_directory_bytes: max_directory_bytes(limits),
            max_container_bytes: limits.max_fig_container_bytes,
        })
    }

    pub(crate) fn write_deflated(&mut self, name: &str, entry: DeflatedEntry) -> DesignResult<()> {
        self.begin_entry(&EntryRecord {
            name,
            method: ZIP_METHOD_DEFLATE,
            crc32: entry.crc32,
            compressed_size: entry.bytes.len() as u64,
            uncompressed_size: entry.uncompressed_size,
            local_offset: self.sink.written,
        })?;
        self.sink.write_all(&entry.bytes)
    }

    /// Stores an entry from two reads of the same content: one for the header, one for the data.
    pub(crate) fn write_stored<'s>(
        &mut self,
        name: &str,
        open: impl Fn() -> DesignResult<AssetStream<'s>>,
    ) -> DesignResult<()> {
        let (len, crc32) = drain_stream(name, open()?, &mut self.chunk, |_| Ok(()))?;
        self.begin_entry(&EntryRecord {
            name,
            method: ZIP_METHOD_STORE,
            crc32,
            compressed_size: len,
            uncompressed_size: len,
            local_offset: self.sink.written,
        })?;
        let changed = || {
            DesignError::Codec(format!(
                "content of ZIP entry `{name}` changed between two reads"
            ))
        };
        let stream = open()?;
        if stream.byte_len != len {
            return Err(changed());
        }
        let Self { sink, chunk, .. } = self;
        let copied = drain_stream(name, stream, chunk, |part| sink.write_all(part))?;
        if copied != (len, crc32) {
            return Err(changed());
        }
        Ok(())
    }

    /// Checks the limits for the archive including this entry, then writes its local header.
    fn begin_entry(&mut self, record: &EntryRecord<'_>) -> DesignResult<()> {
        validate_zip_entry_name(record.name)?;
        if record.name.len() > usize::from(u16::MAX) {
            return Err(codec_err("ZIP entry name exceeds u16::MAX"));
        }
        let central_len = record.central_header_len();
        let end = EndRecord {
            entry_count: self.entry_count + 1,
            directory_size: (self.directory.len() + central_len) as u64,
            directory_offset: self
                .sink
                .written
                .checked_add(record.local_header_len() as u64)
                .and_then(|offset| offset.checked_add(record.compressed_size))
                .ok_or_else(|| codec_err("ZIP archive offset overflow"))?,
        };
        require_within(
            end.directory_size,
            self.max_directory_bytes,
            CENTRAL_DIR_LIMIT,
        )?;
        if let Some(max) = self.max_container_bytes {
            require_within(end.archive_len(), max, "MAX_FIG_CONTAINER_BYTES")?;
        }

        self.reserve_directory(central_len)?;
        record.push_central_header(&mut self.directory);
        self.entry_count = end.entry_count;

        let mut header_reservation = self.budget.try_reserve(0)?;
        let mut header = budgeted_vec(
            record.local_header_len(),
            self.budget,
            &mut header_reservation,
        )?;
        record.push_local_header(&mut header);
        self.sink.write_all(&header)
    }

    fn reserve_directory(&mut self, additional: usize) -> DesignResult<()> {
        let needed = self.directory.len() + additional;
        if needed <= self.directory.capacity() {
            return Ok(());
        }
        let mut grown_reservation = self.budget.try_reserve(0)?;
        let mut grown = budgeted_vec(
            needed.max(self.directory.capacity() * 2),
            self.budget,
            &mut grown_reservation,
        )?;
        grown.extend_from_slice(&self.directory);
        self.directory = grown;
        self._directory_reservation = grown_reservation;
        Ok(())
    }

    /// Writes the central directory and returns the SHA-256 hex and length of the whole archive.
    pub(crate) fn finish(mut self) -> DesignResult<(String, u64)> {
        let end = EndRecord {
            entry_count: self.entry_count,
            directory_size: self.directory.len() as u64,
            directory_offset: self.sink.written,
        };
        self.sink.write_all(&self.directory)?;
        let mut tail = Vec::with_capacity(end.encoded_len());
        end.push(&mut tail);
        self.sink.write_all(&tail)?;
        self.sink.out.flush().map_err(design_from_io)?;
        Ok((hex::encode(self.sink.hasher.finalize()), self.sink.written))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::super::{ZipWriteEntry, write_zip_archive};
    use super::*;
    use crate::ir::hash::sha256_hex;

    const FOUR_GIB: u64 = 1 << 32;

    fn record(name: &str, size: u64, local_offset: u64) -> EntryRecord<'_> {
        EntryRecord {
            name,
            method: ZIP_METHOD_STORE,
            crc32: 0x1234_5678,
            compressed_size: size,
            uncompressed_size: size,
            local_offset,
        }
    }

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn u64_at(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    fn write_one(
        limits: &DesignLimits,
        reads: [AssetStream<'static>; 2],
    ) -> (DesignResult<(String, u64)>, usize) {
        let budget = RequestMemoryBudget::default();
        let mut out = Vec::new();
        let pending = Cell::new(Some(reads.map(Some)));
        let open = || {
            let mut left = pending.take().unwrap();
            let next = left.iter_mut().find_map(Option::take).unwrap();
            pending.set(Some(left));
            Ok(next)
        };
        let result = ZipStreamWriter::new(&mut out, &budget, limits).and_then(|mut writer| {
            writer.write_stored("images/a", open)?;
            writer.finish()
        });
        (result, budget.current_bytes())
    }

    #[test]
    fn streamed_archive_equals_the_in_memory_archive() {
        let large = (0..STREAM_CHUNK_BYTES * 2 + 17)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        let entries = BTreeMap::from(
            [
                ("canvas.fig", large.clone(), true),
                ("images/empty", Vec::new(), false),
                ("images/large", large, false),
                ("meta.json", b"{}".to_vec(), true),
                ("videos/\u{e7}.mp4", b"clip".to_vec(), false),
            ]
            .map(|(name, data, deflate)| (name.to_owned(), ZipWriteEntry { data, deflate })),
        );
        let expected = write_zip_archive(&entries).unwrap();

        let budget = RequestMemoryBudget::default();
        let mut out = Vec::new();
        let mut writer = ZipStreamWriter::new(&mut out, &budget, &DesignLimits::default()).unwrap();
        for (name, entry) in &entries {
            if entry.deflate {
                let reservation = budget.try_reserve(entry.data.len()).unwrap();
                let deflated =
                    DeflatedEntry::compress(entry.data.clone(), reservation, &budget).unwrap();
                writer.write_deflated(name, deflated).unwrap();
            } else {
                writer
                    .write_stored(name, || Ok(AssetStream::from_slice(&entry.data)))
                    .unwrap();
            }
        }
        let (sha256, bytes_len) = writer.finish().unwrap();
        assert!(out == expected, "archives differ");
        assert_eq!(sha256, sha256_hex(&expected));
        assert_eq!(bytes_len, expected.len() as u64);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn a_source_that_changes_or_misstates_its_length_fails() {
        let declared = |bytes: &'static [u8], byte_len: u64| AssetStream {
            byte_len,
            ..AssetStream::from_slice(bytes)
        };
        let whole = AssetStream::from_slice;
        for (reads, expected) in [
            ([whole(b"abcd"), whole(b"abcx")], "changed between"),
            ([whole(b"abcd"), whole(b"abcde")], "changed between"),
            ([whole(b"abcd"), declared(b"abc", 4)], "ends after 3"),
            ([whole(b"abcd"), declared(b"abcde", 4)], "longer than"),
            ([declared(b"abc", 4), whole(b"abc")], "ends after 3"),
            ([declared(b"abcde", 4), whole(b"abcde")], "longer than"),
        ] {
            let (result, held_bytes) = write_one(&DesignLimits::default(), reads);
            let err = result.unwrap_err();
            assert!(
                matches!(&err, DesignError::Codec(msg) if msg.contains(expected)),
                "{expected}: {err:?}"
            );
            assert_eq!(held_bytes, 0);
        }
    }

    #[test]
    fn container_and_directory_limits_apply_to_the_final_size() {
        let reads = || {
            [
                AssetStream::from_slice(b"abcd"),
                AssetStream::from_slice(b"abcd"),
            ]
        };
        let archive_len = 76 + 2 * "images/a".len() as u64 + 4 + ZIP_EOCD_BYTES as u64;
        let limits = |max| DesignLimits {
            max_fig_input_bytes: 1,
            max_fig_container_bytes: Some(max),
            ..DesignLimits::default()
        };
        let (result, _) = write_one(&limits(archive_len), reads());
        assert_eq!(result.unwrap().1, archive_len);
        let (result, held_bytes) = write_one(&limits(archive_len - 1), reads());
        assert!(matches!(
            result,
            Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_CONTAINER_BYTES",
                actual,
                max,
            }) if actual == archive_len && max == archive_len - 1
        ));
        assert_eq!(held_bytes, 0);

        let one_entry = DesignLimits {
            max_zip_entries: 1,
            ..DesignLimits::default()
        };
        let budget = RequestMemoryBudget::default();
        let mut out = Vec::new();
        let mut writer = ZipStreamWriter::new(&mut out, &budget, &one_entry).unwrap();
        let err = writer
            .write_stored(&"n".repeat(1024), || Ok(AssetStream::from_slice(b"")))
            .unwrap_err();
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: CENTRAL_DIR_LIMIT,
                ..
            }
        ));
    }

    #[test]
    fn zip64_extra_fields_appear_only_when_needed() {
        let largest_plain = record("a", U32_SENTINEL - 1, U32_SENTINEL - 1);
        let mut out = Vec::new();
        largest_plain.push_local_header(&mut out);
        assert_eq!(out.len(), 31);
        assert_eq!((u16_at(&out, 4), u32_at(&out, 18)), (20, u32::MAX - 1));
        out.clear();
        largest_plain.push_central_header(&mut out);
        assert_eq!(out.len(), 47);
        assert_eq!((u16_at(&out, 6), u32_at(&out, 42)), (20, u32::MAX - 1));

        let far = record("a", 7, U32_SENTINEL);
        out.clear();
        far.push_local_header(&mut out);
        assert_eq!((out.len(), u16_at(&out, 4)), (far.local_header_len(), 45));
        assert_eq!((u32_at(&out, 18), u16_at(&out, 28)), (7, 0));
        out.clear();
        far.push_central_header(&mut out);
        assert_eq!((out.len(), u16_at(&out, 6)), (far.central_header_len(), 45));
        assert_eq!((u32_at(&out, 20), u32_at(&out, 42)), (7, u32::MAX));
        assert_eq!((u16_at(&out, 47), u16_at(&out, 49)), (1, 8));
        assert_eq!(u64_at(&out, 51), U32_SENTINEL);

        let mixed = EntryRecord {
            compressed_size: 9,
            ..record("a", FOUR_GIB, 0)
        };
        out.clear();
        mixed.push_local_header(&mut out);
        assert_eq!(out.len(), mixed.local_header_len());
        assert_eq!((u32_at(&out, 18), u32_at(&out, 22)), (u32::MAX, u32::MAX));
        assert_eq!((u16_at(&out, 31), u16_at(&out, 33)), (1, 16));
        assert_eq!((u64_at(&out, 35), u64_at(&out, 43)), (FOUR_GIB, 9));
        out.clear();
        mixed.push_central_header(&mut out);
        assert_eq!((u32_at(&out, 20), u32_at(&out, 24)), (9, u32::MAX));
        assert_eq!((u16_at(&out, 49), u64_at(&out, 51)), (8, FOUR_GIB));
    }

    #[test]
    fn zip64_end_records_appear_only_when_needed() {
        let plain = EndRecord {
            entry_count: U16_SENTINEL - 1,
            directory_size: U32_SENTINEL - 1,
            directory_offset: U32_SENTINEL - 1,
        };
        let mut out = Vec::new();
        plain.push(&mut out);
        assert_eq!((out.len(), plain.encoded_len()), (22, 22));

        for end in [
            EndRecord {
                entry_count: U16_SENTINEL,
                ..plain
            },
            EndRecord {
                directory_size: U32_SENTINEL,
                ..plain
            },
            EndRecord {
                directory_offset: U32_SENTINEL,
                ..plain
            },
        ] {
            out.clear();
            end.push(&mut out);
            assert_eq!((out.len(), end.encoded_len()), (98, 98));
            assert_eq!((u32_at(&out, 0), u64_at(&out, 4)), (ZIP64_EOCD_SIG, 44));
            assert_eq!(u64_at(&out, 24), end.entry_count);
            assert_eq!(u64_at(&out, 32), end.entry_count);
            assert_eq!(u64_at(&out, 40), end.directory_size);
            assert_eq!(u64_at(&out, 48), end.directory_offset);
            assert_eq!(u32_at(&out, 56), ZIP64_LOCATOR_SIG);
            let zip64_offset = end.directory_offset + end.directory_size;
            assert_eq!((u64_at(&out, 64), u32_at(&out, 72)), (zip64_offset, 1));
            assert_eq!(u32_at(&out, 76), ZIP_EOCD_SIG);
            assert_eq!(u64::from(u16_at(&out, 86)), end.entry_count);
        }
    }

    #[cfg(unix)]
    #[test]
    fn importer_accepts_zip64_records_in_a_sparse_archive() {
        use std::os::unix::fs::FileExt;

        use crate::fs_section::FileSection;
        use crate::kiwi::wire::zip_dir::ZipDirectory;

        let big = record("images/big", FOUR_GIB + 5, 0);
        let small = EntryRecord {
            crc32: crc32fast::hash(b"abc"),
            ..record(
                "images/small",
                3,
                big.local_header_len() as u64 + big.compressed_size,
            )
        };
        let file = tempfile::tempfile().unwrap();
        let mut directory = Vec::new();
        for entry in [&big, &small] {
            let mut header = Vec::new();
            entry.push_local_header(&mut header);
            file.write_all_at(&header, entry.local_offset).unwrap();
            entry.push_central_header(&mut directory);
        }
        let data_offset = small.local_offset + small.local_header_len() as u64;
        file.write_all_at(b"abc", data_offset).unwrap();
        let end = EndRecord {
            entry_count: 2,
            directory_size: directory.len() as u64,
            directory_offset: data_offset + 3,
        };
        end.push(&mut directory);
        file.write_all_at(&directory, end.directory_offset).unwrap();

        let budget = RequestMemoryBudget::default();
        let section = FileSection::from_file(file, "sparse.fig").unwrap();
        assert_eq!(section.len(), end.archive_len());
        let parsed = ZipDirectory::open(&section, &budget, &DesignLimits::default()).unwrap();
        let [first, second] = parsed.entries() else {
            panic!("expected two entries, got {parsed:?}");
        };
        assert_eq!(first.uncompressed_size(), FOUR_GIB + 5);
        let mut reservation = budget.try_reserve(0).unwrap();
        let bytes = second.read(3, "TEST", &budget, &mut reservation).unwrap();
        assert_eq!(bytes, b"abc");
    }
}
