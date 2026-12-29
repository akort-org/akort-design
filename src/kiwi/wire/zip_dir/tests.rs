//! The central directory: Zip64 records, extents and names.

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
