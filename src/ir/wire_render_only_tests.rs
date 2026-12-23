use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::ir::{WireGuid, WireNodeSlice};
use crate::kiwi::stream::WireStoreReader;
use crate::kiwi::{KiwiValue, encode_message, try_default_fig_schema};
use crate::limits::DesignLimits;

const MIB: usize = 1024 * 1024;

/// Bytes that do not compress.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u8
    };
    (0..len).map(|_| next()).collect()
}

fn read(reader: &RetainedRecordReader, range: WireByteRange) -> DesignResult<Vec<u8>> {
    reader.with_record(range, |bytes| Ok(bytes.to_vec()))
}

fn build(
    budget: &RequestMemoryBudget,
    records: &[Vec<u8>],
) -> (RetainedMessage, Vec<WireByteRange>) {
    let mut builder = RetainedMessageBuilder::new(budget).unwrap();
    let ranges = records
        .iter()
        .map(|record| builder.push_record(record).unwrap())
        .collect();
    (builder.finish().unwrap(), ranges)
}

fn records_of(message: &RenderOnlyMessage) -> &RecordBlocks {
    match &message.0 {
        Storage::Blocks(message) => &message.records,
        Storage::Flat(_) => panic!("expected compressed blocks"),
    }
}

fn block_lens(message: &RenderOnlyMessage) -> Vec<usize> {
    let blocks = &records_of(message).blocks;
    blocks.iter().map(|block| block.raw_len as usize).collect()
}

fn slot_bytes(slots: usize) -> usize {
    slots * size_of::<WireBlobSlice>()
}

fn held_bytes(builder: &RetainedMessageBuilder<'_>) -> usize {
    builder.writer.pending.capacity()
        + builder.writer.records.heap_bytes()
        + builder.blob_data.capacity()
        + slot_bytes(builder.blob_slices.capacity())
}

fn assert_codec_error<T: fmt::Debug>(result: DesignResult<T>, part: &str) {
    match result {
        Err(DesignError::Codec(message)) => assert!(message.contains(part), "{message}"),
        other => panic!("expected a codec error, got {other:?}"),
    }
}

fn assert_over_budget<T: fmt::Debug>(result: DesignResult<T>) {
    match result {
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }) => {}
        other => panic!("expected a budget error, got {other:?}"),
    }
}

#[test]
fn new_and_share_hand_out_the_message_itself() {
    let message = RenderOnlyMessage::new(vec![1, 2, 3]);
    let shared = message.share().unwrap();
    assert_eq!(*shared, [1, 2, 3]);
    assert!(Arc::ptr_eq(&shared, &message.clone().share().unwrap()));
    assert_eq!(message, RenderOnlyMessage::new(vec![1, 2, 3]));
    assert_ne!(message, RenderOnlyMessage::new(vec![1, 2]));
    assert_eq!(format!("{message:?}"), "RenderOnlyMessage(3 bytes)");

    let budget = RequestMemoryBudget::new(MIB);
    let (blocks, _) = build(&budget, &[vec![1, 2, 3]]);
    assert_codec_error(blocks.message.share(), "compressed blocks");
    assert_eq!(blocks.message, blocks.message.clone());
    assert_ne!(blocks.message, message);
}

#[test]
fn records_and_blobs_round_trip_in_any_order() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    let first = builder.push_record(b"first").unwrap();
    builder.push_blob(b"blob 0").unwrap();
    builder.skip_blob().unwrap();
    assert_codec_error(builder.push_record(b""), "empty");
    let second = builder.push_record(b"second record").unwrap();
    builder.push_blob(b"").unwrap();
    let retained = builder.finish().unwrap();

    let reader = retained.message.record_reader(&budget).unwrap();
    assert_eq!(read(&reader, second).unwrap(), b"second record");
    assert_eq!(read(&reader, first).unwrap(), b"first");

    let [kept, pruned, empty] = retained.blob_slices[..] else {
        panic!("expected three blobs, got {:?}", retained.blob_slices);
    };
    assert_eq!(retained.message.blob_payload(kept).unwrap(), b"blob 0");
    assert_eq!(retained.message.blob_payload(empty).unwrap(), b"");
    assert_codec_error(retained.message.blob_payload(pruned), "pruned");
    assert_eq!(pruned.payload_range, PRUNED_RANGE);
    assert!(
        retained
            .blob_slices
            .iter()
            .all(|s| s.entry_range == PRUNED_RANGE)
    );
}

#[test]
fn ranges_outside_the_message_are_errors() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    builder.push_record(&[0; 8]).unwrap();
    builder.push_blob(&[0; 8]).unwrap();
    let blocks = builder.finish().unwrap();
    for mut message in [RenderOnlyMessage::new(vec![0; 8]), blocks.message] {
        for range in [
            WireByteRange::new(4, 5),
            WireByteRange::new(9, 0),
            WireByteRange::new(u32::MAX, u32::MAX),
            PRUNED_RANGE,
        ] {
            let slice = WireBlobSlice {
                entry_range: PRUNED_RANGE,
                payload_range: range,
            };
            let mut reservation = budget.try_reserve(message.retained_bytes()).unwrap();
            let reader = message.record_reader(&budget).unwrap();
            assert_codec_error(read(&reader, range), "record range");
            drop(reader);
            assert_codec_error(message.blob_payload(slice), "blob");
            assert_codec_error(
                message.retain_records(&[range], &mut reservation),
                "record range",
            );
        }
    }
}

#[test]
fn a_block_takes_whole_records_up_to_its_limit() {
    let budget = RequestMemoryBudget::new(2 * MIB);
    let large = 3 * BLOCK_BYTES;
    for (lens, blocks) in [
        (vec![BLOCK_BYTES - 10, 10, 1], vec![BLOCK_BYTES, 1]),
        (vec![BLOCK_BYTES - 10, 11], vec![BLOCK_BYTES - 10, 11]),
        (vec![BLOCK_BYTES, 1], vec![BLOCK_BYTES, 1]),
        (vec![5, large, 7, 8], vec![5, large, 15]),
        (vec![BLOCK_BYTES + 1], vec![BLOCK_BYTES + 1]),
    ] {
        let records: Vec<_> = (1..).zip(&lens).map(|(i, &len)| noise(i, len)).collect();
        let (retained, ranges) = build(&budget, &records);
        assert_eq!(block_lens(&retained.message), blocks);
        assert_eq!(records_of(&retained.message).extents.len(), blocks.len());
        let reader = retained.message.record_reader(&budget).unwrap();
        for (record, &range) in records.iter().zip(&ranges) {
            assert_eq!(read(&reader, range).unwrap(), *record);
        }
    }
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn records_of_one_block_inflate_once() {
    let budget = RequestMemoryBudget::new(MIB);
    let records = [noise(1, 100), noise(2, 200), noise(3, BLOCK_BYTES)];
    let (retained, ranges) = build(&budget, &records);
    let held = budget.current_bytes();
    let reader = retained.message.record_reader(&budget).unwrap();
    let cached = || Arc::clone(reader.cached.lock().unwrap().as_ref().unwrap());

    assert_eq!(read(&reader, ranges[0]).unwrap(), records[0]);
    let block = cached();
    assert_eq!(read(&reader, ranges[1]).unwrap(), records[1]);
    assert!(Arc::ptr_eq(&block, &cached()));
    assert_eq!(budget.current_bytes(), held + 300);
    assert_eq!(read(&reader, ranges[2]).unwrap(), records[2]);
    assert!(!Arc::ptr_eq(&block, &cached()));
    assert_eq!(budget.current_bytes(), held + 300 + BLOCK_BYTES);
    drop(block);
    assert_eq!(budget.current_bytes(), held + BLOCK_BYTES);
    drop(reader);
    assert_eq!(budget.current_bytes(), held);
}

#[test]
fn reads_nest_and_stay_charged_until_the_last_user_is_done() {
    let budget = RequestMemoryBudget::new(MIB);
    let records = [noise(1, BLOCK_BYTES), noise(2, BLOCK_BYTES)];
    let (retained, ranges) = build(&budget, &records);
    let held = budget.current_bytes();
    let reader = retained.message.record_reader(&budget).unwrap();
    reader
        .with_record(ranges[1], |outer| {
            assert_eq!(read(&reader, ranges[0])?, records[0]);
            assert_eq!(budget.current_bytes(), held + 2 * BLOCK_BYTES);
            assert_eq!(read(&reader, ranges[1])?, outer);
            assert_eq!(outer, records[1]);
            Ok(())
        })
        .unwrap();
    assert_eq!(budget.current_bytes(), held + BLOCK_BYTES);
}

#[test]
fn a_block_that_does_not_match_its_length_is_an_error() {
    let budget = RequestMemoryBudget::new(MIB);
    for (raw_len, part) in [(99, "past its recorded length"), (101, "inflate failed")] {
        let (mut retained, _) = build(&budget, &[noise(1, 100)]);
        let Storage::Blocks(message) = &mut retained.message.0 else {
            panic!("expected compressed blocks");
        };
        Arc::get_mut(message).unwrap().records.blocks[0].raw_len = raw_len;
        let reader = retained.message.record_reader(&budget).unwrap();
        let held = budget.current_bytes();
        assert_codec_error(read(&reader, WireByteRange::new(0, 10)), part);
        assert_eq!(budget.current_bytes(), held);
    }
}

#[test]
fn retaining_records_checks_the_list_and_keeps_a_flat_message() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut message = RenderOnlyMessage::new(b"onetwo".to_vec());
    let mut reservation = budget.try_reserve(100).unwrap();
    let (one, two) = (WireByteRange::new(0, 3), WireByteRange::new(3, 3));
    message
        .retain_records(&[one, two], &mut reservation)
        .unwrap();
    message.retain_records(&[two], &mut reservation).unwrap();
    assert_eq!(reservation.bytes(), 100);
    assert_eq!(*message.share().unwrap(), *b"onetwo");
    assert!(matches!(
        message.retain_records(&[two, one], &mut reservation),
        Err(DesignError::Internal(_))
    ));
}

#[test]
fn retaining_records_frees_the_others() {
    let budget = RequestMemoryBudget::new(4 * MIB);
    let records: Vec<_> = (0..12).map(|i| noise(i, 20_000)).collect();
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    let ranges: Vec<_> = records
        .iter()
        .map(|record| builder.push_record(record).unwrap())
        .collect();
    builder.push_blob(b"kept blob").unwrap();
    let RetainedMessage {
        mut message,
        blob_slices,
        mut reservation,
    } = builder.finish().unwrap();
    assert_eq!(block_lens(&message), [60_000; 4]);

    for (kept, blocks) in [
        (vec![0, 1, 1, 4, 7, 11], vec![60_000, 40_000]),
        (vec![4, 7], vec![40_000]),
        (vec![], vec![]),
    ] {
        let (held, charged) = (message.retained_bytes(), reservation.bytes());
        let keep: Vec<_> = kept.iter().map(|&i: &usize| ranges[i]).collect();
        message.retain_records(&keep, &mut reservation).unwrap();
        let freed = held - message.retained_bytes();
        assert!(freed > 30_000, "{freed}");
        assert_eq!(charged - reservation.bytes(), freed);
        assert_eq!(budget.current_bytes(), reservation.bytes());
        assert_eq!(block_lens(&message), blocks);

        let reader = message.record_reader(&budget).unwrap();
        for (i, record) in records.iter().enumerate() {
            if kept.contains(&i) {
                assert_eq!(read(&reader, ranges[i]).unwrap(), *record);
            } else {
                assert_codec_error(read(&reader, ranges[i]), "record range");
            }
        }
        assert_eq!(message.blob_payload(blob_slices[0]).unwrap(), b"kept blob");
    }
    drop((message, blob_slices, reservation));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn a_failed_retain_changes_nothing() {
    let budget = RequestMemoryBudget::new(4 * MIB);
    let records = [noise(1, 40_000), noise(2, 40_000), noise(3, 40_000)];
    let (expected, _) = build(&budget, &records);
    let (retained, ranges) = build(&budget, &records);
    let RetainedMessage {
        mut message,
        mut reservation,
        ..
    } = retained;
    let [a, b, c] = ranges[..] else {
        panic!("expected three ranges, got {ranges:?}");
    };
    let charged = reservation.bytes();
    let mut refused = |keep: &[WireByteRange]| {
        let before = budget.current_bytes();
        let error = message.retain_records(keep, &mut reservation).unwrap_err();
        assert_eq!(message, expected.message);
        assert_eq!(reservation.bytes(), charged);
        assert_eq!(budget.current_bytes(), before);
        error
    };

    let inside_a = WireByteRange::new(a.offset + 1, 5);
    for keep in [[b, a], [a, inside_a]] {
        assert!(matches!(refused(&keep), DesignError::Internal(_)));
    }
    for unknown in [
        WireByteRange::new(120_000, 1),
        WireByteRange::new(39_999, 2),
    ] {
        assert_codec_error::<()>(Err(refused(&[unknown])), "record range");
    }
    let hog = budget
        .try_reserve(budget.remaining_bytes() - 1_000)
        .unwrap();
    assert_over_budget::<()>(Err(refused(&[a, c])));
    drop(hog);

    let clone = message.clone();
    assert!(matches!(
        message.retain_records(&[a], &mut reservation),
        Err(DesignError::Internal(_))
    ));
    drop(clone);
    let reader = message.record_reader(&budget).unwrap();
    assert!(matches!(
        message.retain_records(&[a], &mut reservation),
        Err(DesignError::Internal(_))
    ));
    drop(reader);
    let mut small = budget.try_reserve(message.retained_bytes() - 1).unwrap();
    assert!(matches!(
        message.retain_records(&[a], &mut small),
        Err(DesignError::Internal(_))
    ));
    assert_eq!(small.bytes(), message.retained_bytes() - 1);

    message
        .retain_records(&[a, b, c], &mut reservation)
        .unwrap();
    assert_eq!(message, expected.message);
    assert_eq!(reservation.bytes(), charged);
}

#[test]
fn reservation_covers_what_is_held_and_ends_with_it() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    for i in 1..=600_usize {
        builder.push_record(&noise(i as u64, i)).unwrap();
        builder.push_blob(&[9; 10]).unwrap();
        assert_eq!(budget.current_bytes(), held_bytes(&builder));
    }
    let retained = builder.finish().unwrap();
    assert_eq!(block_lens(&retained.message).len(), 3);
    assert!(retained.message.retained_bytes() >= 175_000 + 6_000);
    assert_eq!(
        retained.reservation.bytes(),
        retained.message.retained_bytes() + slot_bytes(retained.blob_slices.capacity())
    );
    assert_eq!(budget.current_bytes(), retained.reservation.bytes());
    drop(retained);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn a_vector_grows_by_what_fits_when_doubling_does_not() {
    let budget = RequestMemoryBudget::new(100);
    let mut reservation = budget.try_reserve(0).unwrap();
    let mut items: Vec<u8> = Vec::new();
    reserve_charged(&mut items, 60, &budget, &mut reservation).unwrap();
    items.extend([1; 60]);
    reserve_charged(&mut items, 30, &budget, &mut reservation).unwrap();
    items.extend([2; 30]);
    assert_over_budget(reserve_charged(&mut items, 11, &budget, &mut reservation));
    assert_eq!((items.capacity(), reservation.bytes()), (90, 90));
    assert!(budget.peak_bytes() <= 100);
}

#[test]
fn a_budget_that_is_too_small_fails_and_keeps_what_was_pushed() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    let kept = builder.push_record(&[1; 60]).unwrap();
    let next = noise(2, BLOCK_BYTES);
    // The first margin has no room for the block list, the second none for the compressor.
    for margin in [0, 1_000] {
        let hog = budget
            .try_reserve(budget.remaining_bytes() - margin)
            .unwrap();
        assert_over_budget(builder.push_record(&next));
        assert_over_budget(builder.push_blob(&next));
        assert_eq!(budget.current_bytes(), hog.bytes() + held_bytes(&builder));
    }
    assert_over_budget(builder.push_blob(&vec![3; MIB]));

    let range = builder.push_record(&next).unwrap();
    assert_eq!(range, WireByteRange::new(60, BLOCK_BYTES as u32));
    builder.push_blob(b"blob").unwrap();
    let retained = builder.finish().unwrap();
    assert!(budget.peak_bytes() <= MIB);
    assert_eq!(retained.blob_slices.len(), 1);
    let reader = retained.message.record_reader(&budget).unwrap();
    assert_eq!(read(&reader, kept).unwrap(), [1; 60]);
    assert_eq!(read(&reader, range).unwrap(), next);

    let hog = budget.try_reserve(budget.remaining_bytes()).unwrap();
    assert_over_budget(read(&reader, kept));
    drop(hog);
    assert_eq!(read(&reader, kept).unwrap(), [1; 60]);
    drop((reader, retained));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn offsets_stop_before_the_pruned_marker() {
    let max = u32::MAX as usize;
    assert_eq!(
        next_range(max - 2, 1).unwrap(),
        WireByteRange::new(u32::MAX - 2, 1)
    );
    for (offset, len) in [(max - 1, 1), (max, 0), (1, max), (usize::MAX, 1)] {
        assert_codec_error(next_range(offset, len), "u32 offsets");
    }
}

#[test]
fn the_reader_can_be_shared_between_threads() {
    fn assert_shareable<T: Send + Sync + 'static>(_: &T) {}
    let budget = RequestMemoryBudget::new(2 * MIB);
    let flat = RenderOnlyMessage::new(vec![5; 4])
        .record_reader(&budget)
        .unwrap();
    assert_shareable(&flat);
    assert_eq!(read(&flat, WireByteRange::new(1, 2)).unwrap(), [5, 5]);

    let records: Vec<_> = (0..4).map(|i| noise(i, 40_000)).collect();
    let (retained, ranges) = build(&budget, &records);
    let reader = retained.message.record_reader(&budget).unwrap();
    let poisoned = catch_unwind(AssertUnwindSafe(|| {
        let _guard = reader.cached.lock().unwrap();
        panic!("poisons the cache lock");
    }));
    assert!(poisoned.is_err() && reader.cached.is_poisoned());
    std::thread::scope(|scope| {
        for start in 0..4 {
            let (reader, records, ranges) = (&reader, &records, &ranges);
            scope.spawn(move || {
                for i in (0..20).map(|step| (start + step) % 4) {
                    assert_eq!(read(reader, ranges[i]).unwrap(), records[i]);
                }
            });
        }
    });
}

#[test]
fn a_store_reader_reads_kept_records_and_blobs_and_refuses_the_rest() {
    let schema = try_default_fig_schema().unwrap();
    let (budget, limits) = (RequestMemoryBudget::new(MIB), DesignLimits::default());
    let object = |entries: Vec<(&str, KiwiValue)>| {
        KiwiValue::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
    };
    let guid = object(vec![
        ("sessionID", KiwiValue::Uint(1)),
        ("localID", KiwiValue::Uint(2)),
    ]);
    let record =
        encode_message(schema, "NodeChange", &object(vec![("guid", guid.clone())])).unwrap();
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    let node = WireNodeSlice {
        range: builder.push_record(&record).unwrap(),
        record_order: 0,
        is_removed: false,
    };
    builder.push_blob(b"kept").unwrap();
    builder.skip_blob().unwrap();
    let retained = builder.finish().unwrap();
    let wire_guid = WireGuid::new(1, 2);
    let store = CompactWireStore {
        node_slices: BTreeMap::from([(wire_guid, vec![node])]),
        blob_slices: retained.blob_slices,
        render_only: Some(retained.message),
        ..CompactWireStore::default()
    };

    let reader = WireStoreReader::open_for_render(schema, &store, &budget, &limits).unwrap();
    assert_eq!(reader.blob_payload(&store, 0).unwrap(), Some(&b"kept"[..]));
    assert_codec_error(reader.blob_payload(&store, 1), "pruned");
    assert_eq!(reader.blob_payload(&store, 2).unwrap(), None);
    let (value, _charge) = reader
        .decode_primary_node_change(schema, &store, wire_guid, &budget, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(value.field("guid"), Some(&guid));

    assert_codec_error(reader.slice(node.range), "compressed blocks");
    assert_codec_error(reader.blob_entry_bytes(&store, 0), "compressed blocks");
    assert_codec_error(
        reader.primary_node_slice_bytes(&store, wire_guid),
        "compressed blocks",
    );
    let mut slices = reader.node_slice_bytes(&store, wire_guid);
    assert_codec_error(slices.next().unwrap(), "compressed blocks");
    assert!(catch_unwind(AssertUnwindSafe(|| reader.raw_bytes().len())).is_err());
}
