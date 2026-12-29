//! The copy that is made while a file is hashed.

use std::fs::Metadata;
use std::path::PathBuf;

use super::*;

fn temp_file(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.fig");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

/// Writes over the bytes from `offset` on in the same file and puts the modification time back.
fn rewrite_in_place(path: &Path, before: &Metadata, offset: u64, byte: u8) {
    let mut file = File::options().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    let rest = (before.len() - offset) as usize;
    io::Write::write_all(&mut file, &vec![byte; rest]).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
}

fn read_at(section: &FileSection, range: Range<u64>) -> DesignResult<Vec<u8>> {
    let mut out = vec![0; (range.end - range.start) as usize];
    section.read_exact_at(range.start, &mut out)?;
    Ok(out)
}

fn assert_invalid(result: DesignResult<impl fmt::Debug>, expected: &str) {
    let err = result.unwrap_err();
    assert!(
        matches!(&err, DesignError::InvalidParams(msg) if msg.contains(expected)),
        "{err:?}"
    );
}

#[test]
fn the_copy_holds_the_ranges_and_nothing_else() {
    let chunk = STREAM_CHUNK_BYTES as u64;
    let bytes = pattern(3 * STREAM_CHUNK_BYTES + 17);
    let len = bytes.len() as u64;
    let (_dir, path) = temp_file(&bytes);
    let section = FileSection::open_external(&path).unwrap();
    let budget = RequestMemoryBudget::default();
    // Unsorted: inside a chunk, over two chunk borders, two that touch at a border, and the end.
    let ranges = [
        len - 3..len,
        10..20,
        chunk - 5..2 * chunk + 5,
        3 * chunk - 8..3 * chunk,
        3 * chunk..3 * chunk + 4,
        40..40,
    ];
    let (digest, copy) = section.digest_and_copy(&ranges, &budget).unwrap();
    assert_eq!(digest, section.digest().unwrap());
    assert_eq!((copy.len(), copy.label()), (len, section.label()));
    let kept: u64 = ranges.iter().map(|range| range.end - range.start).sum();
    assert_eq!(budget.current_bytes() as u64, kept);

    for range in ranges {
        let expected = &bytes[range.start as usize..range.end as usize];
        assert_eq!(read_at(&copy, range).unwrap(), expected);
    }
    let joined = 3 * chunk - 8..3 * chunk + 4;
    assert_eq!(
        read_at(&copy, joined.clone()).unwrap(),
        &bytes[joined.start as usize..joined.end as usize]
    );
    for outside in [0..4, 9..12, 18..21, 20..21, 15..chunk, len - 4..len] {
        assert_invalid(read_at(&copy, outside), "was not copied");
    }
    assert_invalid(read_at(&copy, len - 1..len + 1), "is outside file");
    assert_invalid(copy.digest(), "was not copied");
    copy.verify_unchanged().unwrap();

    let reader = copy.reader(10, 10).unwrap();
    drop(copy);
    assert_eq!(budget.current_bytes() as u64, kept);
    drop(reader);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn a_rewrite_in_place_after_the_hash_does_not_reach_the_copy() {
    let bytes = pattern(STREAM_CHUNK_BYTES + 100);
    let (_dir, path) = temp_file(&bytes);
    let before = std::fs::metadata(&path).unwrap();
    let section = FileSection::open_external(&path).unwrap();
    let range = 50..STREAM_CHUNK_BYTES as u64 + 50;
    let (digest, copy) = section
        .digest_and_copy(
            std::slice::from_ref(&range),
            &RequestMemoryBudget::default(),
        )
        .unwrap();

    rewrite_in_place(&path, &before, 0, 0xee);
    section.verify_unchanged().unwrap();
    assert_eq!(read_at(&section, 50..54).unwrap(), [0xee; 4]);
    assert_eq!(
        read_at(&copy, range.clone()).unwrap(),
        &bytes[range.start as usize..range.end as usize]
    );
    assert_eq!(digest.sha256, hex::encode(Sha256::digest(&bytes)));
}

#[test]
fn a_rewrite_in_place_during_the_hash_leaves_hash_and_copy_equal() {
    let len = 4 * STREAM_CHUNK_BYTES;
    let (_dir, path) = temp_file(&pattern(len));
    let before = std::fs::metadata(&path).unwrap();
    let section = FileSection::open_external(&path).unwrap();
    let whole = 0..len as u64;
    let budget = RequestMemoryBudget::default();
    let mut copy = RangeCopy::new(std::slice::from_ref(&whole), len as u64, &budget).unwrap();
    let mut byte = 0;
    let digest = section
        .digest_chunks(|offset, chunk| {
            copy.append(offset, chunk);
            byte += 1;
            rewrite_in_place(&path, &before, 0, byte);
        })
        .unwrap();
    assert!(byte >= 4);
    let kept = read_at(&section.with_copy(copy), whole).unwrap();
    assert_eq!(digest.sha256, hex::encode(Sha256::digest(&kept)));
    assert_ne!(digest.sha256, section.digest().unwrap().sha256);
}

#[test]
fn a_change_that_shows_during_the_hash_is_an_error() {
    let (_dir, path) = temp_file(&pattern(100));
    let section = FileSection::open_external(&path).unwrap();
    std::fs::write(&path, b"short").unwrap();
    let budget = RequestMemoryBudget::default();
    let err = section
        .digest_and_copy(std::slice::from_ref(&(0..10)), &budget)
        .unwrap_err();
    assert!(matches!(err, DesignError::Merge(_)), "{err:?}");
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn bad_ranges_are_errors() {
    let (_dir, path) = temp_file(&pattern(100));
    let section = FileSection::open_external(&path).unwrap();
    let budget = RequestMemoryBudget::default();
    let range = |start: u64, end: u64| Range { start, end };
    for (ranges, expected) in [
        (vec![range(20, 10)], "is reversed or outside"),
        (vec![range(u64::MAX, 0)], "is reversed or outside"),
        (vec![range(0, 101)], "is reversed or outside"),
        (vec![range(101, 101)], "is reversed or outside"),
        (
            vec![range(u64::MAX - 1, u64::MAX)],
            "is reversed or outside",
        ),
        (vec![range(0, 10), range(9, 12)], "overlap"),
        (vec![range(30, 40), range(0, 50)], "overlap"),
        (vec![range(5, 9), range(5, 9)], "overlap"),
        (
            vec![range(0, u64::MAX), range(0, u64::MAX)],
            "is reversed or outside",
        ),
    ] {
        assert_invalid(section.digest_and_copy(&ranges, &budget), expected);
    }
    assert_eq!(budget.peak_bytes(), 0);
    let (_, copy) = section.digest_and_copy(&[], &budget).unwrap();
    assert_invalid(read_at(&copy, 0..1), "was not copied");
}

#[test]
fn the_cap_counts_all_ranges_and_refuses_before_it_allocates() {
    let max = MAX_VERIFIED_IMAGE_BYTES as u64;
    let file = tempfile::tempfile().unwrap();
    file.set_len(2 * max).unwrap();
    let section = FileSection::from_file(file, "sparse.fig").unwrap();
    let budget = RequestMemoryBudget::default();
    let err = section
        .digest_and_copy(&[0..max / 2, max..max + max / 2 + 1], &budget)
        .unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded { limit: "MAX_VERIFIED_IMAGE_BYTES", actual, max: cap }
                if actual == max + 1 && cap == max
        ),
        "{err:?}"
    );
    assert_eq!(budget.peak_bytes(), 0);

    let (spans, total) = plan_spans(&[max..max + max / 2, 0..max / 2], 2 * max).unwrap();
    assert_eq!((spans.len(), total), (2, MAX_VERIFIED_IMAGE_BYTES));

    let small = RequestMemoryBudget::new(9);
    let err = section
        .digest_and_copy(std::slice::from_ref(&(0..10)), &small)
        .unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "{err:?}"
    );
}
