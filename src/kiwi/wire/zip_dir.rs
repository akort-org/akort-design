//! ZIP central-directory reading from a file, with entries streamed and verified on demand.

use std::io::{self, BufReader, Read};
use std::sync::Arc;

use flate2::bufread::DeflateDecoder;

use crate::error::{DesignError, DesignResult};
use crate::fs_section::{
    FileSection, STREAM_CHUNK_BYTES, SectionReader, design_from_io, io_from_design,
};
use crate::kiwi::wire::compress::{DEFLATE_INFLATE_SCRATCH_BYTES, reserve_additional};
use crate::limits::{
    DesignLimits, MAX_IMAGE_ENCODED_BYTES, MemoryReservation, RequestMemoryBudget,
};

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;

const LOCAL_HEADER_BYTES: usize = 30;
const CENTRAL_HEADER_BYTES: u64 = 46;
const EOCD_BYTES: usize = 22;
const MAX_COMMENT_BYTES: usize = 65_535;
const ZIP64_LOCATOR_BYTES: usize = 20;
const ZIP64_EOCD_BYTES: usize = 56;
/// The Zip64 end record size field excludes its own signature and size fields.
const ZIP64_EOCD_UNCOUNTED_BYTES: u64 = 12;

const U16_SENTINEL: u64 = u16::MAX as u64;
const U32_SENTINEL: u64 = u32::MAX as u64;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_ENCRYPTED: u16 = 0x0001;

const MAX_CENTRAL_DIR_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CENTRAL_DIR_BYTES_PER_ENTRY: u64 = 1024;
const MAX_EXPANSION_RATIO: u64 = 100;

/// Limit name for [`expansion_limit`].
pub(crate) const ENTRY_EXPANSION_LIMIT: &str = "MAX_ZIP_ENTRY_UNCOMPRESSED_BYTES";
pub(crate) const CENTRAL_DIR_LIMIT: &str = "MAX_ZIP_CENTRAL_DIR_BYTES";

fn codec_err(msg: &str) -> DesignError {
    DesignError::Codec(msg.to_owned())
}

fn multi_disk_err() -> DesignError {
    codec_err("multi-disk ZIP archives are unsupported")
}

pub(crate) fn require_within(actual: u64, max: u64, limit: &'static str) -> DesignResult<()> {
    if actual > max {
        return Err(DesignError::LimitExceeded { limit, actual, max });
    }
    Ok(())
}

/// Largest declared size accepted for an entry; guards against deflate bombs.
pub(crate) fn expansion_limit(compressed_size: u64) -> u64 {
    compressed_size
        .saturating_mul(MAX_EXPANSION_RATIO)
        .max(MAX_IMAGE_ENCODED_BYTES as u64)
}

/// Largest central directory accepted; the limit name is [`CENTRAL_DIR_LIMIT`].
pub(crate) fn max_directory_bytes(limits: &DesignLimits) -> u64 {
    (limits.max_zip_entries as u64)
        .saturating_mul(MAX_CENTRAL_DIR_BYTES_PER_ENTRY)
        .min(MAX_CENTRAL_DIR_BYTES)
}

fn in_memory_len(len: u64, budget: &RequestMemoryBudget) -> DesignResult<usize> {
    usize::try_from(len).map_err(|_| DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: len,
        max: budget.limit_bytes() as u64,
    })
}

/// Empty vector with room for `len` items, charged to `reservation` before it is allocated.
pub(crate) fn budgeted_vec<T>(
    len: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<T>> {
    let item_bytes = std::mem::size_of::<T>();
    reserve_additional(budget, reservation, len.saturating_mul(item_bytes))?;
    let out = Vec::with_capacity(len);
    let extra = out.capacity().saturating_sub(len);
    reserve_additional(budget, reservation, extra.saturating_mul(item_bytes))?;
    Ok(out)
}

/// Reads one file range into memory charged to `reservation`.
pub(crate) fn read_range_budgeted(
    file: &FileSection,
    offset: u64,
    len: u64,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let len = in_memory_len(len, budget)?;
    let mut bytes = budgeted_vec(len, budget, reservation)?;
    bytes.resize(len, 0_u8);
    file.read_exact_at(offset, &mut bytes)?;
    Ok(bytes)
}

// Same rules as `validate_zip_entry_name` in `zip.rs`.
fn validate_entry_name(name: &str) -> DesignResult<()> {
    if name.is_empty() {
        return Err(codec_err("empty ZIP entry name"));
    }
    if name.as_bytes().contains(&0) {
        return Err(codec_err("ZIP entry name contains NUL"));
    }
    if name.starts_with('/') || name.contains('\\') {
        return Err(DesignError::Codec(format!(
            "unsafe ZIP entry path: `{name}`"
        )));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(DesignError::Codec(format!(
            "ZIP entry path contains drive prefix: `{name}`"
        )));
    }
    if name.split('/').any(|segment| segment == "..") {
        return Err(DesignError::Codec(format!(
            "ZIP entry path traversal forbidden: `{name}`"
        )));
    }
    Ok(())
}

/// Little-endian cursor over one ZIP record.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, len: usize) -> DesignResult<&'a [u8]> {
        let (head, rest) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| codec_err("truncated ZIP record"))?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> DesignResult<[u8; N]> {
        let mut out = [0_u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u16(&mut self) -> DesignResult<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> DesignResult<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> DesignResult<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
}

/// Disk, central directory disk, entries on this disk, entries, directory size, directory offset.
type EndFields = [u64; 6];

struct EndRecord {
    entry_count: u64,
    directory_size: u64,
    directory_offset: u64,
}

impl EndRecord {
    fn read(file: &FileSection, budget: &RequestMemoryBudget) -> DesignResult<Self> {
        let tail_len = file.len().min((EOCD_BYTES + MAX_COMMENT_BYTES) as u64);
        let tail_offset = file.len() - tail_len;
        let mut tail_reservation = budget.try_reserve(0)?;
        let tail = read_range_budgeted(file, tail_offset, tail_len, budget, &mut tail_reservation)?;
        let last_start = tail
            .len()
            .checked_sub(EOCD_BYTES)
            .ok_or_else(|| codec_err("ZIP archive shorter than EOCD"))?;
        let eocd_index = (0..=last_start)
            .rev()
            .find(|&start| is_eocd(&tail[start..]))
            .ok_or_else(|| codec_err("ZIP End of Central Directory not found"))?;
        let eocd_offset = tail_offset + eocd_index as u64;

        let mut fields = Fields(&tail[eocd_index + 4..]);
        let mut short = [(0_u64, 0_u64); 6];
        for slot in &mut short[..4] {
            *slot = (u64::from(fields.u16()?), U16_SENTINEL);
        }
        for slot in &mut short[4..] {
            *slot = (u64::from(fields.u32()?), U32_SENTINEL);
        }

        let (record, directory_limit) = match read_zip64_end(file, eocd_offset)? {
            Some((wide, zip64_offset)) => {
                let disagrees = short
                    .iter()
                    .zip(wide)
                    .any(|(&(value, sentinel), wide)| value != sentinel && value != wide);
                if disagrees {
                    return Err(codec_err(
                        "ZIP end record disagrees with the Zip64 end record",
                    ));
                }
                (wide, zip64_offset)
            }
            None => {
                if short[4..]
                    .iter()
                    .any(|&(value, sentinel)| value == sentinel)
                {
                    return Err(codec_err(
                        "ZIP end record needs a Zip64 locator, but none was found",
                    ));
                }
                (short.map(|(value, _)| value), eocd_offset)
            }
        };

        let [
            disk,
            directory_disk,
            disk_entries,
            entry_count,
            directory_size,
            directory_offset,
        ] = record;
        if disk != 0 || directory_disk != 0 || disk_entries != entry_count {
            return Err(multi_disk_err());
        }
        if directory_offset
            .checked_add(directory_size)
            .is_none_or(|end| end > directory_limit)
        {
            return Err(codec_err("ZIP central directory extends past EOCD"));
        }
        Ok(Self {
            entry_count,
            directory_size,
            directory_offset,
        })
    }
}

fn is_eocd(record: &[u8]) -> bool {
    record.len() >= EOCD_BYTES
        && record[..4] == EOCD_SIG.to_le_bytes()
        && usize::from(u16::from_le_bytes([record[20], record[21]])) == record.len() - EOCD_BYTES
}

/// Returns the Zip64 end record and its offset, or `None` when the archive has no Zip64 locator.
fn read_zip64_end(file: &FileSection, eocd_offset: u64) -> DesignResult<Option<(EndFields, u64)>> {
    let Some(locator_offset) = eocd_offset.checked_sub(ZIP64_LOCATOR_BYTES as u64) else {
        return Ok(None);
    };
    let mut locator = [0_u8; ZIP64_LOCATOR_BYTES];
    file.read_exact_at(locator_offset, &mut locator)?;
    let mut fields = Fields(&locator);
    if fields.u32()? != ZIP64_LOCATOR_SIG {
        return Ok(None);
    }
    let record_disk = fields.u32()?;
    let record_offset = fields.u64()?;
    let disk_count = fields.u32()?;
    if record_disk != 0 || disk_count > 1 {
        return Err(multi_disk_err());
    }

    let out_of_bounds = || codec_err("Zip64 end record is out of bounds");
    if record_offset
        .checked_add(ZIP64_EOCD_BYTES as u64)
        .is_none_or(|end| end > locator_offset)
    {
        return Err(out_of_bounds());
    }
    let mut record = [0_u8; ZIP64_EOCD_BYTES];
    file.read_exact_at(record_offset, &mut record)?;
    let mut fields = Fields(&record);
    if fields.u32()? != ZIP64_EOCD_SIG {
        return Err(codec_err("invalid Zip64 end record signature"));
    }
    let record_end = fields
        .u64()?
        .checked_add(ZIP64_EOCD_UNCOUNTED_BYTES)
        .filter(|&len| len >= ZIP64_EOCD_BYTES as u64)
        .and_then(|len| record_offset.checked_add(len));
    if record_end.is_none_or(|end| end > locator_offset) {
        return Err(out_of_bounds());
    }
    fields.take(4)?;
    let wide = [
        u64::from(fields.u32()?),
        u64::from(fields.u32()?),
        fields.u64()?,
        fields.u64()?,
        fields.u64()?,
        fields.u64()?,
    ];
    Ok(Some((wide, record_offset)))
}

/// One file entry; holds its own handle on the archive, so it outlives the directory.
#[derive(Clone, Debug)]
pub(crate) struct ZipEntry {
    file: FileSection,
    name: Arc<str>,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_offset: u64,
}

impl ZipEntry {
    /// Parses the next central directory header; `None` for a directory entry.
    fn parse(fields: &mut Fields<'_>, file: &FileSection) -> DesignResult<Option<Self>> {
        if fields.u32()? != CENTRAL_HEADER_SIG {
            return Err(codec_err("invalid ZIP central directory signature"));
        }
        fields.take(4)?;
        let flags = fields.u16()?;
        let method = fields.u16()?;
        fields.take(4)?;
        let crc32 = fields.u32()?;
        let compressed = fields.u32()?;
        let uncompressed = fields.u32()?;
        let name_len = usize::from(fields.u16()?);
        let extra_len = usize::from(fields.u16()?);
        let comment_len = usize::from(fields.u16()?);
        let disk = fields.u16()?;
        fields.take(6)?;
        let local_offset = fields.u32()?;
        let name = std::str::from_utf8(fields.take(name_len)?)
            .map_err(|err| DesignError::Codec(format!("non-UTF-8 ZIP entry name: {err}")))?;
        let extra = fields.take(extra_len)?;
        fields.take(comment_len)?;

        if flags & FLAG_ENCRYPTED != 0 {
            return Err(codec_err("encrypted ZIP entries are unsupported"));
        }
        validate_entry_name(name)?;
        if name.ends_with('/') {
            return Ok(None);
        }
        if disk != 0 {
            return Err(multi_disk_err());
        }
        let [uncompressed_size, compressed_size, local_offset] =
            resolve_zip64_fields([uncompressed, compressed, local_offset], extra, name)?;
        match method {
            METHOD_STORE if compressed_size != uncompressed_size => {
                return Err(DesignError::Codec(format!(
                    "ZIP stored entry `{name}` size mismatch: comp {compressed_size} != uncomp {uncompressed_size}"
                )));
            }
            METHOD_STORE | METHOD_DEFLATE => {}
            other => {
                return Err(DesignError::Codec(format!(
                    "unsupported ZIP compression method {other} for `{name}`"
                )));
            }
        }
        Ok(Some(Self {
            file: file.clone(),
            name: Arc::from(name),
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_offset,
        }))
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn uncompressed_size(&self) -> u64 {
        self.uncompressed_size
    }

    pub(crate) fn expansion_limit(&self) -> u64 {
        expansion_limit(self.compressed_size)
    }

    pub(crate) fn require_size_within(&self, max: u64, limit: &'static str) -> DesignResult<()> {
        require_within(self.uncompressed_size, max, limit)
    }

    /// Checks the local header against the central directory and returns the data offset.
    fn locate_data(&self) -> DesignResult<u64> {
        let mut header = vec![0_u8; LOCAL_HEADER_BYTES + self.name.len()];
        self.file.read_exact_at(self.local_offset, &mut header)?;
        let mut fields = Fields(&header);
        if fields.u32()? != LOCAL_HEADER_SIG {
            return Err(DesignError::Codec(format!(
                "invalid ZIP local header signature for `{}`",
                self.name
            )));
        }
        fields.take(2)?;
        let flags = fields.u16()?;
        let method = fields.u16()?;
        // Sizes and CRC may be zero here when a data descriptor follows, so only the central ones count.
        fields.take(16)?;
        let name_len = usize::from(fields.u16()?);
        let extra_len = u64::from(fields.u16()?);
        if flags & FLAG_ENCRYPTED != 0
            || method != self.method
            || name_len != self.name.len()
            || fields.0 != self.name.as_bytes()
        {
            return Err(DesignError::Codec(format!(
                "ZIP local header of `{}` does not match the central directory",
                self.name
            )));
        }
        self.local_offset
            .checked_add(header.len() as u64)
            .and_then(|end| end.checked_add(extra_len))
            .ok_or_else(|| codec_err("ZIP local data offset overflow"))
    }

    /// Fresh verified stream over the uncompressed bytes; owns the budget for its buffers.
    pub(crate) fn open(&self, budget: &RequestMemoryBudget) -> DesignResult<ZipEntryReader> {
        let scratch = budget.try_reserve(DEFLATE_INFLATE_SCRATCH_BYTES + STREAM_CHUNK_BYTES)?;
        let section = self
            .file
            .reader(self.locate_data()?, self.compressed_size)?;
        let buffered = BufReader::with_capacity(STREAM_CHUNK_BYTES, section);
        let data = if self.method == METHOD_DEFLATE {
            EntryData::Deflated(DeflateDecoder::new(buffered))
        } else {
            EntryData::Stored(buffered)
        };
        Ok(ZipEntryReader {
            data,
            name: Arc::clone(&self.name),
            remaining: self.uncompressed_size,
            expected_crc: self.crc32,
            hasher: crc32fast::Hasher::new(),
            state: ReadState::Reading,
            _scratch: scratch,
        })
    }

    /// Reads the whole entry into memory charged to `reservation`.
    pub(crate) fn read(
        &self,
        max_bytes: u64,
        limit: &'static str,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<Vec<u8>> {
        self.require_size_within(max_bytes, limit)?;
        let len = in_memory_len(self.uncompressed_size, budget)?;
        let mut bytes = budgeted_vec(len, budget, reservation)?;
        self.open(budget)?
            .read_to_end(&mut bytes)
            .map_err(design_from_io)?;
        Ok(bytes)
    }
}

/// Replaces 32-bit sentinels with the Zip64 extra field values, which appear in this same order.
fn resolve_zip64_fields(short: [u32; 3], extra: &[u8], name: &str) -> DesignResult<[u64; 3]> {
    let mut values = short.map(u64::from);
    if !values.contains(&U32_SENTINEL) {
        return Ok(values);
    }
    let missing = || {
        DesignError::Codec(format!(
            "ZIP entry `{name}` lacks a required Zip64 extra field value"
        ))
    };
    let mut fields = Fields(extra);
    let mut zip64 = loop {
        let id = fields.u16().map_err(|_| missing())?;
        let len = usize::from(fields.u16().map_err(|_| missing())?);
        let payload = fields.take(len).map_err(|_| missing())?;
        if id == ZIP64_EXTRA_ID {
            break Fields(payload);
        }
    };
    for value in &mut values {
        if *value == U32_SENTINEL {
            *value = zip64.u64().map_err(|_| missing())?;
        }
    }
    Ok(values)
}

/// Validated file entries of a ZIP archive, sorted by name.
#[derive(Debug)]
pub(crate) struct ZipDirectory {
    entries: Vec<ZipEntry>,
    _reservation: MemoryReservation,
}

impl ZipDirectory {
    pub(crate) fn open(
        file: &FileSection,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let end = EndRecord::read(file, budget)?;
        let max_entries = limits.max_zip_entries as u64;
        require_within(end.entry_count, max_entries, "MAX_ZIP_ENTRIES")?;
        require_within(
            end.directory_size,
            max_directory_bytes(limits),
            CENTRAL_DIR_LIMIT,
        )?;
        if end.entry_count.saturating_mul(CENTRAL_HEADER_BYTES) > end.directory_size {
            return Err(codec_err("truncated ZIP central directory"));
        }

        let mut reservation = budget.try_reserve(0)?;
        let mut entries = read_entries(file, &end, budget, &mut reservation)?;
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        if let Some(pair) = entries.windows(2).find(|pair| pair[0].name == pair[1].name) {
            return Err(DesignError::Codec(format!(
                "duplicate ZIP entry name: `{}`",
                pair[0].name
            )));
        }
        entries.sort_unstable_by(|a, b| (a.local_offset, &a.name).cmp(&(b.local_offset, &b.name)));
        validate_extents(&entries, end.directory_offset, budget)?;
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            entries,
            _reservation: reservation,
        })
    }

    pub(crate) fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }
}

fn read_entries(
    file: &FileSection,
    end: &EndRecord,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<ZipEntry>> {
    let mut directory_reservation = budget.try_reserve(0)?;
    let directory = read_range_budgeted(
        file,
        end.directory_offset,
        end.directory_size,
        budget,
        &mut directory_reservation,
    )?;
    let count = in_memory_len(end.entry_count, budget)?;
    let mut entries = budgeted_vec(count, budget, reservation)?;
    let mut fields = Fields(&directory);
    for _ in 0..count {
        if let Some(entry) = ZipEntry::parse(&mut fields, file)? {
            let shared_name_bytes = entry.name.len() + 2 * std::mem::size_of::<usize>();
            reserve_additional(budget, reservation, shared_name_bytes)?;
            entries.push(entry);
        }
    }
    // Leftover records mean a wrong entry count, which would silently drop images.
    if !fields.0.is_empty() {
        return Err(codec_err(
            "ZIP central directory is larger than its declared entries",
        ));
    }
    Ok(entries)
}

/// Requires header-to-data-end extents that neither overlap nor pass the central directory.
fn validate_extents(
    entries_by_offset: &[ZipEntry],
    directory_offset: u64,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let _header_scratch = budget.try_reserve(LOCAL_HEADER_BYTES + usize::from(u16::MAX))?;
    let mut previous_end = 0_u64;
    for entry in entries_by_offset {
        if entry.local_offset < previous_end {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{}` overlaps another entry",
                entry.name
            )));
        }
        let header_bytes = (LOCAL_HEADER_BYTES + entry.name.len()) as u64;
        if entry
            .local_offset
            .checked_add(header_bytes)
            .is_none_or(|end| end > directory_offset)
        {
            return Err(DesignError::Codec(format!(
                "ZIP local header out of bounds for `{}`",
                entry.name
            )));
        }
        previous_end = entry
            .locate_data()?
            .checked_add(entry.compressed_size)
            .filter(|&end| end <= directory_offset)
            .ok_or_else(|| {
                DesignError::Codec(format!(
                    "ZIP entry `{}` payload extends past central directory",
                    entry.name
                ))
            })?;
    }
    Ok(())
}

enum EntryData {
    Stored(BufReader<SectionReader>),
    Deflated(DeflateDecoder<BufReader<SectionReader>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadState {
    Reading,
    Verified,
    Failed,
}

/// Yields exactly the declared bytes; the read that returns the last one also checks size and CRC.
pub(crate) struct ZipEntryReader {
    data: EntryData,
    name: Arc<str>,
    remaining: u64,
    expected_crc: u32,
    hasher: crc32fast::Hasher,
    state: ReadState,
    _scratch: MemoryReservation,
}

impl ZipEntryReader {
    fn read_data(&mut self, buf: &mut [u8]) -> DesignResult<usize> {
        let result = match &mut self.data {
            EntryData::Stored(reader) => reader.read(buf),
            EntryData::Deflated(reader) => reader.read(buf),
        };
        result.map_err(|err| match design_from_io(err) {
            DesignError::Io(err) => {
                DesignError::Codec(format!("ZIP entry `{}` cannot be read: {err}", self.name))
            }
            inner => inner,
        })
    }

    fn read_checked(&mut self, buf: &mut [u8]) -> DesignResult<usize> {
        let want = usize::try_from(self.remaining).map_or(buf.len(), |left| left.min(buf.len()));
        if want > 0 {
            let read = self.read_data(&mut buf[..want])?;
            if read == 0 {
                return Err(DesignError::Codec(format!(
                    "ZIP entry `{}` ends {} bytes before its declared size",
                    self.name, self.remaining
                )));
            }
            self.hasher.update(&buf[..read]);
            self.remaining -= read as u64;
            if self.remaining == 0 {
                self.verify_end()?;
            }
            return Ok(read);
        }
        if self.remaining == 0 {
            self.verify_end()?;
        }
        Ok(0)
    }

    fn verify_end(&mut self) -> DesignResult<()> {
        if self.read_data(&mut [0_u8; 1])? != 0 {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{}` is longer than its declared size",
                self.name
            )));
        }
        let actual = std::mem::take(&mut self.hasher).finalize();
        if actual != self.expected_crc {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{}` CRC-32 mismatch: expected 0x{:08x}, got 0x{actual:08x}",
                self.name, self.expected_crc
            )));
        }
        self.state = ReadState::Verified;
        Ok(())
    }
}

impl Read for ZipEntryReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = match self.state {
            ReadState::Verified => return Ok(0),
            ReadState::Failed => Err(DesignError::Codec(format!(
                "ZIP entry `{}` cannot be read after an earlier error",
                self.name
            ))),
            ReadState::Reading => self.read_checked(buf),
        };
        result.map_err(|err| {
            self.state = ReadState::Failed;
            io_from_design(err)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const DATA: &[u8] = b"stored entry payload";

    fn local_header(name: &str) -> Vec<u8> {
        let mut out = LOCAL_HEADER_SIG.to_le_bytes().to_vec();
        out.extend_from_slice(&[0; 22]);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0; 2]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(DATA);
        out
    }

    /// `sizes` is `[uncompressed, compressed, local offset]`, as stored in the 32-bit fields.
    fn central_header(name: &str, sizes: [u32; 3], zip64_values: &[u64]) -> Vec<u8> {
        let mut extra = Vec::new();
        if !zip64_values.is_empty() {
            // An unrelated field comes first, so the parser has to skip it.
            extra.extend_from_slice(&[0x55, 0x54, 1, 0, 9]);
            extra.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
            extra.extend_from_slice(&((zip64_values.len() * 8) as u16).to_le_bytes());
            for value in zip64_values {
                extra.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut out = CENTRAL_HEADER_SIG.to_le_bytes().to_vec();
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&crc32fast::hash(DATA).to_le_bytes());
        out.extend_from_slice(&sizes[1].to_le_bytes());
        out.extend_from_slice(&sizes[0].to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0; 10]);
        out.extend_from_slice(&sizes[2].to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&extra);
        out
    }

    fn eocd(count: u16, size: u32, offset: u32) -> Vec<u8> {
        let mut out = EOCD_SIG.to_le_bytes().to_vec();
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&[0; 2]);
        out
    }

    fn zip64_end(count: u64, size: u64, offset: u64) -> Vec<u8> {
        let mut out = ZIP64_EOCD_SIG.to_le_bytes().to_vec();
        out.extend_from_slice(&44_u64.to_le_bytes());
        out.extend_from_slice(&[0; 12]);
        for value in [count, count, size, offset] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&ZIP64_LOCATOR_SIG.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(offset + size).to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out
    }

    fn open(parts: &[&[u8]]) -> DesignResult<ZipDirectory> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&parts.concat()).unwrap();
        let section = FileSection::from_file(file, "test.fig").unwrap();
        ZipDirectory::open(
            &section,
            &RequestMemoryBudget::default(),
            &DesignLimits::default(),
        )
    }

    fn open_plain(local: &[u8], central: &[u8], count: u16) -> DesignResult<ZipDirectory> {
        let end = eocd(count, central.len() as u32, local.len() as u32);
        open(&[local, central, &end])
    }

    fn assert_codec_err(result: DesignResult<ZipDirectory>, expected: &str) {
        let err = result.unwrap_err();
        assert!(
            matches!(&err, DesignError::Codec(msg) if msg.contains(expected)),
            "{err:?}"
        );
    }

    #[test]
    fn zip64_records_replace_sentinels() {
        let local = local_header("a.bin");
        let len = DATA.len() as u32;
        let central = central_header("a.bin", [u32::MAX, len, u32::MAX], &[u64::from(len), 0]);
        let (size, offset) = (central.len() as u64, local.len() as u64);
        let sentinel_end = eocd(u16::MAX, u32::MAX, u32::MAX);
        let wide = zip64_end(1, size, offset);

        let directory = open(&[&local, &central, &wide, &sentinel_end]).unwrap();
        let [entry] = directory.entries() else {
            panic!("expected one entry, got {directory:?}");
        };
        assert_eq!((entry.name(), entry.uncompressed_size()), ("a.bin", 20));
        let budget = RequestMemoryBudget::default();
        let mut reservation = budget.try_reserve(0).unwrap();
        let bytes = entry.read(20, "TEST", &budget, &mut reservation).unwrap();
        assert_eq!(bytes, DATA);
        assert_eq!(budget.current_bytes(), reservation.bytes());

        assert_codec_err(
            open(&[&local, &central, &sentinel_end]),
            "needs a Zip64 locator",
        );
        let other_count = eocd(2, u32::MAX, u32::MAX);
        assert_codec_err(
            open(&[&local, &central, &wide, &other_count]),
            "disagrees with the Zip64 end record",
        );
        let short_extra = central_header("a.bin", [u32::MAX, len, u32::MAX], &[u64::from(len)]);
        assert_codec_err(
            open_plain(&local, &short_extra, 1),
            "lacks a required Zip64 extra field value",
        );
    }

    #[test]
    fn overlapping_entries_are_rejected() {
        let len = DATA.len() as u32;
        let first = local_header("a.bin");
        let local = [first.clone(), local_header("b.bin")].concat();
        let central_with_second_at = |offset: u32| {
            [
                central_header("a.bin", [len, len, 0], &[]),
                central_header("b.bin", [len, len, offset], &[]),
            ]
            .concat()
        };
        let second = first.len() as u32;
        assert!(open_plain(&local, &central_with_second_at(second), 2).is_ok());
        for offset in [0, second - 1] {
            assert_codec_err(
                open_plain(&local, &central_with_second_at(offset), 2),
                "overlaps another entry",
            );
        }
    }

    #[test]
    fn duplicate_names_are_rejected() {
        let len = DATA.len() as u32;
        let first = local_header("a.bin");
        let local = [first.clone(), first.clone()].concat();
        let central = [
            central_header("a.bin", [len, len, 0], &[]),
            central_header("a.bin", [len, len, first.len() as u32], &[]),
        ]
        .concat();
        assert_codec_err(
            open_plain(&local, &central, 2),
            "duplicate ZIP entry name: `a.bin`",
        );
    }
}
