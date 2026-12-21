use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::compress::{
    clone_slice_budgeted, compress_raw_deflate_into_reservation,
    decompress_raw_deflate_into_reservation, reserve_additional,
};
use crate::limits::{DesignLimits, MAX_ZIP_ENTRIES, MemoryReservation, RequestMemoryBudget};

const ZIP_LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_VERSION_20: u16 = 20;
const FIXED_DOS_TIME: u16 = 0x0000;
const FIXED_DOS_DATE: u16 = 0x0021;

pub(crate) const ZIP_EOCD_BYTES: usize = 22;
const ZIP_ENTRIES_LEAF_BYTES: usize =
    32 + 11 * (std::mem::size_of::<String>() + std::mem::size_of::<Vec<u8>>());
const ZIP_ENTRIES_INTERNAL_BYTES: usize =
    ZIP_ENTRIES_LEAF_BYTES + 12 * std::mem::size_of::<usize>();
const ZIP_ENTRIES_PER_ENTRY_BYTES: usize = ZIP_ENTRIES_INTERNAL_BYTES.div_ceil(5);

pub(crate) fn zip_entry_framing_bytes(name_len: usize) -> Option<usize> {
    76_usize.checked_add(name_len.checked_mul(2)?)
}

fn codec_err(msg: &str) -> DesignError {
    DesignError::Codec(msg.to_owned())
}

fn budget_overflow(budget: &RequestMemoryBudget) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    }
}

fn validate_zip_entry_name(name: &str) -> DesignResult<()> {
    if name.is_empty() {
        return Err(codec_err("empty ZIP entry name"));
    }
    if name.as_bytes().contains(&0) {
        return Err(codec_err("ZIP entry name contains NUL"));
    }
    if name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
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
    for seg in name.split('/') {
        if seg == ".." {
            return Err(DesignError::Codec(format!(
                "ZIP entry path traversal forbidden: `{name}`"
            )));
        }
    }
    Ok(())
}

fn read_u16_le(bytes: &[u8], offset: usize) -> DesignResult<u16> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| codec_err("ZIP offset overflow"))?;
    let s = bytes
        .get(offset..end)
        .ok_or_else(|| codec_err("unexpected EOF reading ZIP u16"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> DesignResult<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| codec_err("ZIP offset overflow"))?;
    let s = bytes
        .get(offset..end)
        .ok_or_else(|| codec_err("unexpected EOF reading ZIP u32"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub fn read_zip_archive_with_limits(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(BTreeMap<String, Vec<u8>>, MemoryReservation)> {
    if bytes.len() > limits.max_fig_input_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: bytes.len() as u64,
            max: limits.max_fig_input_bytes as u64,
        });
    }
    if bytes.len() < ZIP_EOCD_BYTES {
        return Err(codec_err("ZIP archive shorter than EOCD"));
    }
    let search_start = bytes.len().saturating_sub(ZIP_EOCD_BYTES + 65_535);
    let mut eocd_pos = None;
    for pos in (search_start..=bytes.len() - ZIP_EOCD_BYTES).rev() {
        if read_u32_le(bytes, pos)? == ZIP_EOCD_SIG {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20)?);
            if pos + ZIP_EOCD_BYTES + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| codec_err("ZIP End of Central Directory not found"))?;
    if read_u16_le(bytes, eocd + 4)? != 0 || read_u16_le(bytes, eocd + 6)? != 0 {
        return Err(codec_err("multi-disk ZIP archives are unsupported"));
    }
    let entry_count = usize::from(read_u16_le(bytes, eocd + 10)?);
    if entry_count > limits.max_zip_entries {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            actual: entry_count as u64,
            max: limits.max_zip_entries as u64,
        });
    }
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| codec_err("ZIP central directory range overflow"))?;
    if cd_end > eocd {
        return Err(codec_err("ZIP central directory extends past EOCD"));
    }

    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut reservation = budget.try_reserve(0)?;
    let (mut pos, mut total_uncompressed) = (cd_offset, 0_usize);

    for _ in 0..entry_count {
        if pos + 46 > cd_end {
            return Err(codec_err("truncated ZIP central directory header"));
        }
        if read_u32_le(bytes, pos)? != ZIP_CENTRAL_DIR_SIG {
            return Err(codec_err("invalid ZIP central directory signature"));
        }
        if (read_u16_le(bytes, pos + 8)? & ZIP_FLAG_ENCRYPTED) != 0 {
            return Err(codec_err("encrypted ZIP entries are unsupported"));
        }
        let method = read_u16_le(bytes, pos + 10)?;
        let expected_crc = read_u32_le(bytes, pos + 16)?;
        let comp_size = read_u32_le(bytes, pos + 20)? as usize;
        let uncomp_size = read_u32_le(bytes, pos + 24)? as usize;
        let name_len = usize::from(read_u16_le(bytes, pos + 28)?);
        let extra_len = usize::from(read_u16_le(bytes, pos + 30)?);
        let comment_len = usize::from(read_u16_le(bytes, pos + 32)?);
        let local_offset = read_u32_le(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| codec_err("ZIP entry name length overflow"))?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| codec_err("ZIP central directory stride overflow"))?;
        if next_pos > cd_end {
            return Err(codec_err(
                "ZIP central directory entry extends past central directory",
            ));
        }
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|err| DesignError::Codec(format!("non-UTF-8 ZIP entry name: {err}")))?;
        pos = next_pos;

        validate_zip_entry_name(name)?;
        if name.ends_with('/') {
            continue;
        }
        let projected_total = total_uncompressed.saturating_add(uncomp_size);
        if projected_total > limits.max_zip_uncompressed_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                actual: projected_total as u64,
                max: limits.max_zip_uncompressed_bytes as u64,
            });
        }

        // Local header may omit size/CRC when bit 3 (data descriptor) is set; rely on central directory sizes.
        if local_offset
            .checked_add(30)
            .is_none_or(|end| end > cd_offset)
        {
            return Err(DesignError::Codec(format!(
                "ZIP local header out of bounds for `{name}`"
            )));
        }
        if read_u32_le(bytes, local_offset)? != ZIP_LOCAL_HEADER_SIG {
            return Err(DesignError::Codec(format!(
                "invalid ZIP local header signature for `{name}`"
            )));
        }
        let local_name_len = usize::from(read_u16_le(bytes, local_offset + 26)?);
        let local_extra_len = usize::from(read_u16_le(bytes, local_offset + 28)?);
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(local_name_len))
            .and_then(|v| v.checked_add(local_extra_len))
            .ok_or_else(|| codec_err("ZIP local data offset overflow"))?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| codec_err("ZIP compressed data range overflow"))?;
        if data_end > cd_offset {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name}` payload extends past central directory"
            )));
        }
        let compressed = &bytes[data_start..data_end];
        let remaining_budget = limits
            .max_zip_uncompressed_bytes
            .saturating_sub(total_uncompressed);
        reserve_additional(budget, &mut reservation, name.len())?;
        let mut name_owned = String::new();
        name_owned.reserve_exact(name.len());
        name_owned.push_str(name);
        if name_owned.capacity() > name.len() {
            reserve_additional(budget, &mut reservation, name_owned.capacity() - name.len())?;
        }
        let payload = match method {
            ZIP_METHOD_STORE => {
                if comp_size != uncomp_size {
                    return Err(DesignError::Codec(format!(
                        "ZIP stored entry `{name_owned}` size mismatch: comp {comp_size} != uncomp {uncomp_size}"
                    )));
                }
                if compressed.len() > remaining_budget {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                        actual: (total_uncompressed + compressed.len()) as u64,
                        max: limits.max_zip_uncompressed_bytes as u64,
                    });
                }
                clone_slice_budgeted(compressed, budget, &mut reservation)?
            }
            ZIP_METHOD_DEFLATE => decompress_raw_deflate_into_reservation(
                compressed,
                remaining_budget,
                "MAX_ZIP_UNCOMPRESSED_BYTES",
                budget,
                &mut reservation,
            )?,
            other => {
                return Err(DesignError::Codec(format!(
                    "unsupported ZIP compression method {other} for `{name_owned}`"
                )));
            }
        };
        if payload.len() != uncomp_size {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name_owned}` decompressed length {} != declared {uncomp_size}",
                payload.len()
            )));
        }
        let actual_crc = crc32fast::hash(&payload);
        if actual_crc != expected_crc {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name_owned}` CRC-32 mismatch: expected 0x{expected_crc:08x}, got 0x{actual_crc:08x}"
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(payload.len());
        if !entries.contains_key(&name_owned) {
            let map_bytes = if entries.is_empty() {
                ZIP_ENTRIES_INTERNAL_BYTES.saturating_add(ZIP_ENTRIES_PER_ENTRY_BYTES)
            } else {
                ZIP_ENTRIES_PER_ENTRY_BYTES
            };
            reserve_additional(budget, &mut reservation, map_bytes)?;
        }
        let name_cap = name_owned.capacity();
        if let Some(prev) = entries.insert(name_owned, payload) {
            let released = prev.capacity().saturating_add(name_cap);
            drop(prev);
            let _ = reservation.resize(reservation.bytes().saturating_sub(released));
        }
    }

    Ok((entries, reservation))
}

pub fn read_zip_archive_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(BTreeMap<String, Vec<u8>>, MemoryReservation)> {
    read_zip_archive_with_limits(bytes, budget, &DesignLimits::default())
}

pub fn read_zip_archive(bytes: &[u8]) -> DesignResult<BTreeMap<String, Vec<u8>>> {
    let budget = RequestMemoryBudget::default();
    let (entries, _reservation) = read_zip_archive_with_budget(bytes, &budget)?;
    Ok(entries)
}

#[derive(Debug, Clone)]
pub struct ZipWriteEntry {
    pub data: Vec<u8>,
    pub deflate: bool,
}

fn write_zip_archive_inner(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
    max_entries: usize,
    max_archive_bytes: Option<usize>,
    max_uncompressed_bytes: Option<usize>,
) -> DesignResult<Vec<u8>> {
    if entries.len() > max_entries {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            actual: entries.len() as u64,
            max: max_entries as u64,
        });
    }
    let entry_count =
        u16::try_from(entries.len()).map_err(|_| codec_err("ZIP entry count exceeds u16::MAX"))?;
    let archive_overflow_err = || {
        if let Some(max_bytes) = max_archive_bytes {
            DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual: u64::MAX,
                max: max_bytes as u64,
            }
        } else {
            budget_overflow(budget)
        }
    };

    struct PreparedEntry<'a> {
        name: &'a [u8],
        flags: u16,
        method: u16,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
        local_offset: u32,
        payload: Cow<'a, [u8]>,
    }

    let mut reservation = budget.try_reserve(0)?;
    let mut prepared = Vec::new();
    if !entries.is_empty() {
        let meta_bytes = entries
            .len()
            .checked_mul(std::mem::size_of::<PreparedEntry<'_>>())
            .ok_or_else(|| budget_overflow(budget))?;
        reserve_additional(budget, &mut reservation, meta_bytes)?;
        prepared.reserve_exact(entries.len());
        if prepared.capacity() > entries.len() {
            let extra_meta = (prepared.capacity() - entries.len())
                .checked_mul(std::mem::size_of::<PreparedEntry<'_>>())
                .ok_or_else(|| budget_overflow(budget))?;
            reserve_additional(budget, &mut reservation, extra_meta)?;
        }
    }

    let (mut local_total, mut cd_total, mut total_uncompressed) = (0_usize, 0_usize, 0_usize);
    for (name, entry) in entries {
        validate_zip_entry_name(name)?;
        let name_bytes = name.as_bytes();
        let _ = u16::try_from(name_bytes.len())
            .map_err(|_| codec_err("ZIP entry name exceeds u16::MAX"))?;
        total_uncompressed = total_uncompressed
            .checked_add(entry.data.len())
            .ok_or_else(|| {
                if let Some(max_uncomp) = max_uncompressed_bytes {
                    DesignError::LimitExceeded {
                        limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                        actual: u64::MAX,
                        max: max_uncomp as u64,
                    }
                } else {
                    budget_overflow(budget)
                }
            })?;
        if let Some(max_uncomp) = max_uncompressed_bytes
            && total_uncompressed > max_uncomp
        {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                actual: total_uncompressed as u64,
                max: max_uncomp as u64,
            });
        }
        let flags = if name.is_ascii() { 0 } else { ZIP_FLAG_UTF8 };
        let crc = crc32fast::hash(&entry.data);
        let (method, payload) = if entry.deflate {
            (
                ZIP_METHOD_DEFLATE,
                Cow::Owned(compress_raw_deflate_into_reservation(
                    &entry.data,
                    budget,
                    &mut reservation,
                )?),
            )
        } else {
            (ZIP_METHOD_STORE, Cow::Borrowed(entry.data.as_slice()))
        };
        let comp_size = u32::try_from(payload.len())
            .map_err(|_| codec_err("ZIP compressed entry exceeds u32::MAX"))?;
        let uncomp_size = u32::try_from(entry.data.len())
            .map_err(|_| codec_err("ZIP uncompressed entry exceeds u32::MAX"))?;
        let local_offset = u32::try_from(local_total)
            .map_err(|_| codec_err("ZIP archive offset exceeds u32::MAX"))?;

        local_total = local_total
            .checked_add(30)
            .and_then(|v| v.checked_add(name_bytes.len()))
            .and_then(|v| v.checked_add(payload.len()))
            .ok_or_else(archive_overflow_err)?;
        cd_total = cd_total
            .checked_add(46)
            .and_then(|v| v.checked_add(name_bytes.len()))
            .ok_or_else(archive_overflow_err)?;
        if let Some(max_bytes) = max_archive_bytes {
            let running = local_total
                .checked_add(cd_total)
                .and_then(|v| v.checked_add(ZIP_EOCD_BYTES))
                .ok_or_else(archive_overflow_err)?;
            if running > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_FIG_INPUT_BYTES",
                    actual: running as u64,
                    max: max_bytes as u64,
                });
            }
        }
        prepared.push(PreparedEntry {
            name: name_bytes,
            flags,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_offset,
            payload,
        });
    }

    let cd_offset = u32::try_from(local_total)
        .map_err(|_| codec_err("ZIP central directory offset exceeds u32::MAX"))?;
    let cd_size = u32::try_from(cd_total)
        .map_err(|_| codec_err("ZIP central directory size exceeds u32::MAX"))?;
    let total_archive_bytes = local_total
        .checked_add(cd_total)
        .and_then(|v| v.checked_add(ZIP_EOCD_BYTES))
        .ok_or_else(archive_overflow_err)?;
    if let Some(max_bytes) = max_archive_bytes
        && total_archive_bytes > max_bytes
    {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: total_archive_bytes as u64,
            max: max_bytes as u64,
        });
    }

    reserve_additional(budget, &mut reservation, total_archive_bytes)?;
    let mut out = Vec::new();
    out.reserve_exact(total_archive_bytes);
    if out.capacity() > total_archive_bytes {
        reserve_additional(
            budget,
            &mut reservation,
            out.capacity() - total_archive_bytes,
        )?;
    }

    for e in &prepared {
        let name_len = e.name.len() as u16;
        out.extend_from_slice(&ZIP_LOCAL_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&e.flags.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&e.crc.to_le_bytes());
        out.extend_from_slice(&e.comp_size.to_le_bytes());
        out.extend_from_slice(&e.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(e.name);
        out.extend_from_slice(&e.payload);
    }
    for e in &prepared {
        let name_len = e.name.len() as u16;
        out.extend_from_slice(&ZIP_CENTRAL_DIR_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&e.flags.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&e.crc.to_le_bytes());
        out.extend_from_slice(&e.comp_size.to_le_bytes());
        out.extend_from_slice(&e.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&[0_u8; 12]);
        out.extend_from_slice(&e.local_offset.to_le_bytes());
        out.extend_from_slice(e.name);
    }
    out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&[0_u8; 4]);
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    debug_assert_eq!(out.len(), total_archive_bytes);
    Ok(out)
}

pub fn write_zip_archive_with_limits(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    write_zip_archive_inner(
        entries,
        budget,
        limits.max_zip_entries,
        Some(limits.max_fig_input_bytes),
        Some(limits.max_zip_uncompressed_bytes),
    )
}

pub fn write_zip_archive_with_budget_and_limit(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
    max_archive_bytes: Option<usize>,
) -> DesignResult<Vec<u8>> {
    write_zip_archive_inner(entries, budget, MAX_ZIP_ENTRIES, max_archive_bytes, None)
}

pub fn write_zip_archive_with_budget(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    write_zip_archive_with_budget_and_limit(entries, budget, None)
}

pub fn write_zip_archive(entries: &BTreeMap<String, ZipWriteEntry>) -> DesignResult<Vec<u8>> {
    write_zip_archive_with_budget(entries, &RequestMemoryBudget::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_zip_archive_with_limits_enforces_max_uncompressed_bytes() {
        let budget = RequestMemoryBudget::default();
        let limits = DesignLimits {
            max_zip_uncompressed_bytes: 1_024,
            ..DesignLimits::default()
        };
        let entries = BTreeMap::from([
            (
                "a.bin".to_owned(),
                ZipWriteEntry {
                    data: vec![0_u8; 600],
                    deflate: true,
                },
            ),
            (
                "b.bin".to_owned(),
                ZipWriteEntry {
                    data: vec![0_u8; 500],
                    deflate: true,
                },
            ),
        ]);
        let err = write_zip_archive_with_limits(&entries, &budget, &limits).unwrap_err();
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                actual: 1_100,
                max: 1_024,
            }
        ));
        assert_eq!(budget.current_bytes(), 0);
    }
}
