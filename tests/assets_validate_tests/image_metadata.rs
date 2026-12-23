//! The PNG stream decoder charges metadata only when it buffers some, and before it does.

use std::io::{Read, Write as _};

use akort_design::assets::png_budget::{decode_png_stream, verify_png_stream};
use akort_design::assets::strict_asset_limits;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::AssetStream;
use akort_design::limits::{MAX_IMAGE_EDGE, RequestMemoryBudget};
use flate2::{Compression, write::ZlibEncoder};

use crate::image_reduce::{MIB, ShortReads, chunk, encode_rgba8, noise, with_chunk};

const EDGE: usize = 512;
const EXIF_BYTES: usize = 300 * 1024;
const OUTPUT_BYTES: usize = EDGE * EDGE * 4;
/// Input buffer and decoder state (128 KiB), three unfilter windows, two raw rows and one output row.
const ROW_SCRATCH_BYTES: usize = 128 * 1024 + 3 * 176_130 + 2 * 2_049 + 2_048;
/// Buffer growth holds the old and the doubled buffer; afterwards the clone replaces the old one.
const EXIF_CHARGE: usize = 3 * EXIF_BYTES;
/// The 512 KiB metadata limit plus one row of the widest image, three times.
const MAX_METADATA_CHARGE: usize = 3 * (512 * 1024 + MAX_IMAGE_EDGE as usize * 8);

fn image() -> Vec<u8> {
    encode_rgba8((EDGE as u32, EDGE as u32), &noise(OUTPUT_BYTES))
}

fn exif() -> Vec<u8> {
    chunk(b"eXIf", &vec![7; EXIF_BYTES])
}

fn before_iend(png: &[u8], extra: &[u8]) -> Vec<u8> {
    let iend = png.len() - 12;
    [&png[..iend], extra, &png[iend..]].concat()
}

/// Decodes `png` within `limit` and returns the pixels with the peak of the budget.
fn decode_within(stream: AssetStream<'_>, limit: usize) -> DesignResult<(Vec<u8>, usize)> {
    let budget = RequestMemoryBudget::new(limit);
    let decoded = decode_png_stream(stream, &strict_asset_limits(), &budget);
    let decoded = decoded.map(|image| image.pixels);
    assert_eq!(budget.current_bytes(), 0, "decode leaked budget");
    decoded.map(|pixels| (pixels, budget.peak_bytes()))
}

fn assert_over_budget<T: std::fmt::Debug>(result: DesignResult<T>, label: &str) {
    let err = result.expect_err(label);
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "{label}: {err}"
    );
}

#[test]
fn image_without_metadata_is_not_charged_for_any() {
    let png = image();
    let expected = ROW_SCRATCH_BYTES + OUTPUT_BYTES;
    let (_, peak) = decode_within(AssetStream::from_slice(&png), 2 * MIB).expect("2 MiB");
    assert_eq!(peak, expected);
    assert_over_budget(
        decode_within(AssetStream::from_slice(&png), expected - 1),
        "one byte short",
    );
}

#[test]
fn buffered_metadata_is_charged_and_fails_closed() {
    let png = with_chunk(&image(), &exif());
    let expected = ROW_SCRATCH_BYTES + OUTPUT_BYTES + EXIF_CHARGE;
    assert!(expected > 2 * MIB, "{expected}");
    assert_over_budget(
        decode_within(AssetStream::from_slice(&png), 2 * MIB),
        "eXIf at 2 MiB",
    );
    assert_over_budget(
        decode_within(AssetStream::from_slice(&png), expected - 1),
        "one byte short",
    );
    let (_, peak) = decode_within(AssetStream::from_slice(&png), expected).expect("exact budget");
    assert_eq!(peak, expected);

    let budget = RequestMemoryBudget::default();
    verify_png_stream(
        AssetStream::from_slice(&png),
        None,
        &strict_asset_limits(),
        &budget,
    )
    .expect("verify");
    assert_eq!(budget.peak_bytes(), ROW_SCRATCH_BYTES + EXIF_CHARGE);
}

#[test]
fn split_reads_do_not_hide_a_metadata_chunk() {
    struct OneByte<'a>(&'a [u8]);
    impl Read for OneByte<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let count = out.len().min(1);
            self.0.read(&mut out[..count])
        }
    }

    let png = with_chunk(&image(), &exif());
    let byte_len = png.len() as u64;
    let expected = ROW_SCRATCH_BYTES + OUTPUT_BYTES + EXIF_CHARGE;
    for one_byte in [false, true] {
        let open = || {
            let data = png.as_slice();
            let reader: Box<dyn Read + Send + '_> = if one_byte {
                Box::new(OneByte(data))
            } else {
                Box::new(ShortReads { data, calls: 0 })
            };
            AssetStream { byte_len, reader }
        };
        let (_, peak) = decode_within(open(), expected).expect("split reads");
        assert_eq!(peak, expected);
        assert_over_budget(decode_within(open(), expected - 1), "split reads");
    }
}

#[test]
fn chunks_that_the_decoder_never_buffers_cost_nothing() {
    let plain = image();
    let (pixels, plain_peak) =
        decode_within(AssetStream::from_slice(&plain), 2 * MIB).expect("plain");

    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::best());
    zlib.write_all(&vec![0; 32 * MIB]).expect("compress");
    let bomb = zlib.finish().expect("compress");
    let compressed = |prefix: &[u8]| [prefix, &bomb].concat();
    let cases = [
        with_chunk(&plain, &chunk(b"iCCP", &compressed(b"icc\0\0"))),
        with_chunk(&plain, &chunk(b"zTXt", &compressed(b"key\0\0"))),
        with_chunk(&plain, &chunk(b"iTXt", &compressed(b"key\0\x01\0\0\0"))),
        with_chunk(&plain, &chunk(b"tEXt", &vec![b'x'; 2 * MIB])),
        with_chunk(&plain, &chunk(b"teSt", &vec![b'x'; 2 * MIB])),
        before_iend(&plain, &exif()),
        before_iend(&plain, &chunk(b"zTXt", &compressed(b"key\0\0"))),
    ];
    for (index, png) in cases.iter().enumerate() {
        let (decoded, peak) = decode_within(AssetStream::from_slice(png), 2 * MIB)
            .unwrap_or_else(|err| panic!("case {index}: {err}"));
        assert!(decoded == pixels, "case {index} changed pixels");
        assert_eq!(peak, plain_peak, "case {index}");
    }
}

#[test]
fn metadata_chunk_with_a_false_length_is_bounded() {
    let mut lying = exif();
    lying[..4].copy_from_slice(&(u32::MAX >> 1).to_be_bytes());
    let png = with_chunk(&image(), &lying);
    let base = ROW_SCRATCH_BYTES + OUTPUT_BYTES;

    let budget = RequestMemoryBudget::default();
    decode_png_stream(
        AssetStream::from_slice(&png),
        &strict_asset_limits(),
        &budget,
    )
    .expect_err("the chunk swallows the image");
    assert_eq!(budget.peak_bytes(), base + MAX_METADATA_CHARGE);
    assert_eq!(budget.current_bytes(), 0);
    assert_over_budget(
        decode_within(AssetStream::from_slice(&png), 2 * MIB),
        "false length",
    );
}

#[test]
fn repeated_metadata_chunks_are_charged_together() {
    const { assert!(3 * EXIF_CHARGE > MAX_METADATA_CHARGE) };
    let repeated = [exif(), exif(), exif()].concat();
    let png = with_chunk(&image(), &repeated);
    let (_, peak) =
        decode_within(AssetStream::from_slice(&png), 64 * MIB).expect("duplicate eXIf is ignored");
    assert_eq!(peak, ROW_SCRATCH_BYTES + OUTPUT_BYTES + MAX_METADATA_CHARGE);
}
