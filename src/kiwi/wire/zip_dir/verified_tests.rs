//! Entries that are opened from their description, over the file and over a copy of their extent.

use std::io::Write;
use std::ops::Range;

use flate2::Compression;
use flate2::write::DeflateEncoder;

use super::*;

const FLAG_DESCRIPTOR: u16 = 0x0008;

struct Member {
    name: &'static str,
    method: u16,
    flags: u16,
    data: Vec<u8>,
}

fn members() -> Vec<Member> {
    let member = |name, method, flags, byte: u8| Member {
        name,
        method,
        flags,
        data: (0..200_000_u32).map(|i| (i / 7) as u8 ^ byte).collect(),
    };
    vec![
        member("images/stored", METHOD_STORE, 0, 1),
        member("images/deflated", METHOD_DEFLATE, 0, 2),
        member("images/descriptor", METHOD_DEFLATE, FLAG_DESCRIPTOR, 3),
        Member {
            data: Vec::new(),
            ..member("images/empty", METHOD_STORE, 0, 0)
        },
    ]
}

/// Local headers carry an extra field that the central ones lack.
fn archive(members: &[Member]) -> FileSection {
    let (mut local, mut central) = (Vec::new(), Vec::new());
    for member in members {
        let packed = if member.method == METHOD_DEFLATE {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&member.data).unwrap();
            encoder.finish().unwrap()
        } else {
            member.data.clone()
        };
        let mut sums = crc32fast::hash(&member.data).to_le_bytes().to_vec();
        sums.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        sums.extend_from_slice(&(member.data.len() as u32).to_le_bytes());
        let has_descriptor = member.flags & FLAG_DESCRIPTOR != 0;
        let name_len = (member.name.len() as u16).to_le_bytes();
        let offset = local.len() as u32;

        local.extend_from_slice(&LOCAL_HEADER_SIG.to_le_bytes());
        local.extend_from_slice(&[20, 0]);
        local.extend_from_slice(&member.flags.to_le_bytes());
        local.extend_from_slice(&member.method.to_le_bytes());
        local.extend_from_slice(&[0; 4]);
        local.extend_from_slice(if has_descriptor { &[0; 12] } else { &sums });
        local.extend_from_slice(&name_len);
        local.extend_from_slice(&5_u16.to_le_bytes());
        local.extend_from_slice(member.name.as_bytes());
        local.extend_from_slice(&[0x55, 0x54, 1, 0, 9]);
        local.extend_from_slice(&packed);
        if has_descriptor {
            local.extend_from_slice(&0x0807_4b50_u32.to_le_bytes());
            local.extend_from_slice(&sums);
        }

        central.extend_from_slice(&CENTRAL_HEADER_SIG.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0]);
        central.extend_from_slice(&member.flags.to_le_bytes());
        central.extend_from_slice(&member.method.to_le_bytes());
        central.extend_from_slice(&[0; 4]);
        central.extend_from_slice(&sums);
        central.extend_from_slice(&name_len);
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(member.name.as_bytes());
    }
    let mut end = EOCD_SIG.to_le_bytes().to_vec();
    end.extend_from_slice(&[0; 4]);
    end.extend_from_slice(&(members.len() as u16).to_le_bytes());
    end.extend_from_slice(&(members.len() as u16).to_le_bytes());
    end.extend_from_slice(&(central.len() as u32).to_le_bytes());
    end.extend_from_slice(&(local.len() as u32).to_le_bytes());
    end.extend_from_slice(&[0; 2]);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[local, central, end].concat()).unwrap();
    FileSection::from_file(file, "members.fig").unwrap()
}

fn described(file: &FileSection) -> Vec<ArchiveEntry> {
    let budget = RequestMemoryBudget::default();
    let directory = ZipDirectory::open(file, &budget, &DesignLimits::default()).unwrap();
    let entries = directory.entries().iter();
    entries
        .map(|entry| entry.archive_entry().unwrap())
        .collect()
}

fn copy_of(file: &FileSection, ranges: &[Range<u64>]) -> FileSection {
    let budget = RequestMemoryBudget::default();
    file.digest_and_copy(ranges, &budget).unwrap().1
}

fn contents(entry: &ZipEntry) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let mut reservation = budget.try_reserve(0)?;
    entry.read(u64::MAX, "TEST", &budget, &mut reservation)
}

#[test]
fn described_entries_read_the_bytes_of_the_directory() {
    let members = members();
    let file = archive(&members);
    let rows = described(&file);
    assert_eq!(rows.len(), members.len());
    let ranges: Vec<_> = rows.iter().map(|row| row.bytes.clone()).collect();
    let copy = copy_of(&file, &ranges);
    for row in &rows {
        let member = members.iter().find(|member| member.name == row.name);
        let expected = &member.unwrap().data;
        for source in [&file, &copy] {
            let entry = ZipEntry::from_archive(source.clone(), row).unwrap();
            assert_eq!(&contents(&entry).unwrap(), expected, "{}", row.name);
            assert_eq!(&entry.archive_entry().unwrap(), row);
        }
    }
}

#[test]
fn an_open_over_the_copy_charges_what_an_open_over_the_file_does() {
    let file = archive(&members());
    let row = &described(&file)[0];
    let copy = copy_of(&file, std::slice::from_ref(&row.bytes));
    let charged = [file, copy].map(|source| {
        let entry = ZipEntry::from_archive(source, row).unwrap();
        let budget = RequestMemoryBudget::default();
        let _reader = entry.open(&budget).unwrap();
        budget.current_bytes()
    });
    assert_eq!(
        charged,
        [DEFLATE_INFLATE_SCRATCH_BYTES + STREAM_CHUNK_BYTES; 2]
    );
}

#[test]
fn a_description_that_does_not_fit_its_extent_is_refused() {
    let file = archive(&members());
    let rows = described(&file);
    let ranges: Vec<_> = rows.iter().map(|row| row.bytes.clone()).collect();
    let copy = copy_of(&file, &ranges);
    let deflated = rows
        .iter()
        .find(|row| row.name == "images/deflated")
        .unwrap();
    let Range { start, end } = deflated.bytes;
    let refused = |what: &str, change: &dyn Fn(&mut ArchiveEntry)| {
        let mut row = deflated.clone();
        change(&mut row);
        for source in [&file, &copy] {
            let result = ZipEntry::from_archive(source.clone(), &row);
            assert!(
                matches!(
                    result,
                    Err(DesignError::Codec(_) | DesignError::InvalidParams(_))
                ),
                "{what}: {result:?}"
            );
        }
    };
    refused("reversed", &|row| {
        row.bytes = Range {
            start: end,
            end: start,
        }
    });
    refused("one byte short", &|row| row.bytes.end -= 1);
    refused("late start", &|row| row.bytes.start += 1);
    refused("empty", &|row| row.bytes.end = start);
    refused("past the file", &|row| row.bytes = u64::MAX - 9..u64::MAX);
    refused("data shorter", &|row| row.compressed_size -= 1);
    refused("data longer", &|row| row.compressed_size += 1);
    refused("data overflows", &|row| row.compressed_size = u64::MAX);
    refused("other name", &|row| {
        row.name = "images/deflate".to_owned();
    });
    refused("other method", &|row| row.method = METHOD_STORE);
    refused("unknown method", &|row| row.method = 12);
    refused("unsafe name", &|row| row.name = "../a".to_owned());

    // One byte more than was copied, with a size that agrees with it.
    let alone = copy_of(&file, std::slice::from_ref(&deflated.bytes));
    let mut longer = deflated.clone();
    longer.bytes.end += 1;
    longer.compressed_size += 1;
    let err = ZipEntry::from_archive(alone, &longer).unwrap_err();
    assert!(
        matches!(&err, DesignError::InvalidParams(msg) if msg.contains("was not copied")),
        "{err:?}"
    );
}

#[test]
fn a_wrong_checksum_or_length_fails_the_read() {
    let file = archive(&members());
    for row in described(&file) {
        if row.uncompressed_size == 0 {
            continue;
        }
        let copy = copy_of(&file, std::slice::from_ref(&row.bytes));
        let other_sum = ArchiveEntry {
            crc32: row.crc32 ^ 1,
            ..row.clone()
        };
        let entry = ZipEntry::from_archive(copy.clone(), &other_sum).unwrap();
        assert!(matches!(contents(&entry), Err(DesignError::Codec(_))));
        if row.method == METHOD_DEFLATE {
            for size in [row.uncompressed_size - 1, row.uncompressed_size + 1] {
                let other_size = ArchiveEntry {
                    uncompressed_size: size,
                    ..row.clone()
                };
                let entry = ZipEntry::from_archive(copy.clone(), &other_size).unwrap();
                assert!(matches!(contents(&entry), Err(DesignError::Codec(_))));
            }
        }
    }
}
