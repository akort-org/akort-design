//! Image reduction validation tests.

use std::io::{self, ErrorKind, Read};

use akort_design::assets::png_budget::{
    IMAGE_DECODE_REDUCED_CODE, ImageReduction, StreamedPng, decode_png_stream, verify_png_stream,
};
use akort_design::assets::{
    strict_asset_limits, verify_image_bytes, verify_image_bytes_with_budget,
};
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::AssetStream;
use akort_design::limits::{DesignLimits, MAX_IMAGE_ENCODED_BYTES, RequestMemoryBudget};
use png::{BitDepth, ColorType};
use sha2::{Digest, Sha256};
use tiny_skia::ColorU8;

use crate::common::crafted_png_header;

pub(crate) const MIB: usize = 1024 * 1024;

pub(crate) fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

fn encode_png(
    (width, height): (u32, u32),
    (color, depth): (ColorType, BitDepth),
    data: &[u8],
    palette: &[u8],
    trns: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    encoder.set_compression(if data.len() > MIB {
        png::Compression::NoCompression
    } else {
        png::Compression::Balanced
    });
    if !palette.is_empty() {
        encoder.set_palette(palette.to_vec());
    }
    if !trns.is_empty() {
        encoder.set_trns(trns.to_vec());
    }
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(data).expect("png data");
    writer.finish().expect("png end");
    out
}

pub(crate) fn encode_rgba8(size: (u32, u32), data: &[u8]) -> Vec<u8> {
    encode_png(size, (ColorType::Rgba, BitDepth::Eight), data, &[], &[])
}

pub(crate) fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    out
}

/// Inserts `extra` right after IHDR.
pub(crate) fn with_chunk(png: &[u8], extra: &[u8]) -> Vec<u8> {
    [&png[..33], extra, &png[33..]].concat()
}

fn capped(max_image_decoded_bytes: usize) -> DesignLimits {
    DesignLimits {
        max_image_decoded_bytes,
        ..strict_asset_limits()
    }
}

fn decode(png: &[u8], limits: &DesignLimits) -> DesignResult<StreamedPng> {
    decode_png_stream(
        AssetStream::from_slice(png),
        limits,
        &RequestMemoryBudget::default(),
    )
}

/// Runs decode and verify on fresh streams and requires both to fail with an empty budget after.
fn both_errors<'a>(label: &str, open: impl Fn() -> AssetStream<'a>) -> [DesignError; 2] {
    let limits = strict_asset_limits();
    let budget = RequestMemoryBudget::default();
    let decoded = decode_png_stream(open(), &limits, &budget).expect_err(label);
    assert_eq!(budget.current_bytes(), 0, "{label}: decode leaked budget");
    let verified = verify_png_stream(open(), None, &limits, &budget).expect_err(label);
    assert_eq!(budget.current_bytes(), 0, "{label}: verify leaked budget");
    [decoded, verified]
}

fn premultiplied(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let pm = ColorU8::from_rgba(px[0], px[1], px[2], px[3]).premultiply();
            [pm.red(), pm.green(), pm.blue(), pm.alpha()]
        })
        .collect()
}

fn box_reference(rgba: &[u8], (width, height): (usize, usize), factor: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for top in (0..height).step_by(factor) {
        for left in (0..width).step_by(factor) {
            let (mut color, mut alpha, mut count) = ([0_u64; 3], 0_u64, 0_u64);
            for y in top..(top + factor).min(height) {
                for x in left..(left + factor).min(width) {
                    let px = &rgba[(y * width + x) * 4..][..4];
                    for (sum, &channel) in color.iter_mut().zip(px) {
                        *sum += u64::from(channel) * u64::from(px[3]);
                    }
                    alpha += u64::from(px[3]);
                    count += 1;
                }
            }
            let nearest = |num: u64, den: u64| ((2 * num + den) / (2 * den)) as u8;
            out.extend(color.map(|sum| nearest(sum, 255 * count)));
            out.push(nearest(alpha, count));
        }
    }
    out
}

/// Yields at most 1021 bytes per read and interrupts every seventh call.
pub(crate) struct ShortReads<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) calls: usize,
}

impl Read for ShortReads<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.calls.is_multiple_of(7) {
            return Err(ErrorKind::Interrupted.into());
        }
        let count = self.data.len().min(out.len()).min(1_021);
        out[..count].copy_from_slice(&self.data[..count]);
        self.data = &self.data[count..];
        Ok(count)
    }
}

/// Yields `data`, then fails once and afterwards claims a clean end of stream.
struct FailsAfter<'a> {
    data: &'a [u8],
    failure: Option<io::Error>,
}

impl Read for FailsAfter<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() {
            return self.failure.take().map_or(Ok(0), Err);
        }
        self.data.read(out)
    }
}

#[test]
fn moontekno_sized_png_is_halved_within_a_small_budget() {
    let pair = [10_u8, 20, 30, 255, 20, 40, 61, 255];
    let pixels = pair.repeat(2_048 * 2_296);
    assert_eq!(pixels.len(), 37_617_664);
    let png = encode_rgba8((4_096, 2_296), &pixels);
    drop(pixels);

    let budget = RequestMemoryBudget::default();
    let decoded = decode_png_stream(
        AssetStream::from_slice(&png),
        &strict_asset_limits(),
        &budget,
    )
    .expect("4096x2296 must decode at half size");
    assert_eq!((decoded.width, decoded.height), (2_048, 1_148));
    assert_eq!(decoded.pixels.len(), 9_404_416);
    assert!(
        decoded
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [15, 30, 46, 255])
    );

    let reduction = decoded.reduction.expect("reduction must be reported");
    assert_eq!(
        reduction,
        ImageReduction {
            source: (4_096, 2_296),
            reduced: (2_048, 1_148),
            factor: 2,
        }
    );
    let diagnostic = reduction.diagnostic("abc123", Some("hero"));
    assert_eq!(IMAGE_DECODE_REDUCED_CODE, "ImageDecodeReduced");
    assert_eq!(diagnostic.code, IMAGE_DECODE_REDUCED_CODE);
    assert_eq!(diagnostic.node_id.as_deref(), Some("hero"));
    for part in ["abc123", "4096x2296", "2048x1148", "factor of 2"] {
        assert!(
            diagnostic.message.contains(part),
            "{part}: {}",
            diagnostic.message
        );
    }

    assert!(
        budget.peak_bytes() < 12 * MIB,
        "peak {}",
        budget.peak_bytes()
    );
    assert_eq!(decoded.reservation.bytes(), decoded.pixels.capacity());
    assert_eq!(budget.current_bytes(), decoded.reservation.bytes());
    drop(decoded);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn box_filter_averages_premultiplied_values_exactly() {
    let (width, height) = (5_usize, 3_usize);
    let mut rgba = noise(width * height * 4);
    let mut set = |x: usize, y: usize, px: [u8; 4]| {
        rgba[(y * width + x) * 4..][..4].copy_from_slice(&px);
    };
    set(0, 0, [255, 0, 0, 255]);
    set(1, 0, [0, 255, 0, 128]);
    set(0, 1, [10, 20, 30, 0]);
    set(1, 1, [255, 255, 255, 1]);
    set(4, 2, [200, 100, 50, 128]);
    let png = encode_rgba8((5, 3), &rgba);

    let halved = decode(&png, &capped(3 * 2 * 4)).expect("factor 2");
    assert_eq!((halved.width, halved.height), (3, 2));
    assert_eq!(halved.pixels[..4], [64, 32, 0, 96]);
    assert_eq!(halved.pixels[20..], [100, 50, 25, 128]);
    assert_eq!(halved.pixels, box_reference(&rgba, (width, height), 2));

    let quartered = decode(&png, &capped(3 * 2 * 4 - 1)).expect("factor 4");
    assert_eq!((quartered.width, quartered.height), (2, 1));
    assert_eq!(quartered.reduction.map(|r| r.factor), Some(4));
    assert_eq!(quartered.pixels, box_reference(&rgba, (width, height), 4));

    let single = decode(&png, &capped(4)).expect("factor 8");
    assert_eq!((single.width, single.height), (1, 1));
    assert_eq!(single.pixels, box_reference(&rgba, (width, height), 8));

    for px in [&halved, &quartered, &single]
        .into_iter()
        .flat_map(|image| image.pixels.as_chunks::<4>().0)
    {
        assert!(px[..3].iter().all(|channel| *channel <= px[3]), "{px:?}");
    }
}

#[test]
fn reduced_16_bit_samples_are_narrowed_before_averaging() {
    let wide = noise(9 * 7 * 8);
    let narrow: Vec<u8> = wide
        .as_chunks::<2>()
        .0
        .iter()
        .map(|be| ((u32::from(u16::from_be_bytes(*be)) + 128) / 257) as u8)
        .collect();
    let png = encode_png(
        (9, 7),
        (ColorType::Rgba, BitDepth::Sixteen),
        &wide,
        &[],
        &[],
    );
    let decoded = decode(&png, &capped(5 * 4 * 4)).expect("factor 2");
    assert_eq!(decoded.pixels, box_reference(&narrow, (9, 7), 2));
}

#[test]
fn unreduced_png_matches_the_image_crate_path_for_every_layout() {
    let palette = noise(256 * 3);
    let palette_alpha = noise(100);
    let trns_gray = [0_u8, 1];
    let trns_rgb = [0_u8, 7, 0, 8, 0, 9];
    let cases: [(ColorType, BitDepth, &[u8], &[u8]); 17] = [
        (ColorType::Rgba, BitDepth::Eight, &[], &[]),
        (ColorType::Rgba, BitDepth::Sixteen, &[], &[]),
        (ColorType::Rgb, BitDepth::Eight, &[], &[]),
        (ColorType::Rgb, BitDepth::Eight, &[], &trns_rgb),
        (ColorType::Rgb, BitDepth::Sixteen, &[], &[]),
        (ColorType::Rgb, BitDepth::Sixteen, &[], &trns_rgb),
        (ColorType::Grayscale, BitDepth::One, &[], &trns_gray),
        (ColorType::Grayscale, BitDepth::Two, &[], &[]),
        (ColorType::Grayscale, BitDepth::Four, &[], &trns_gray),
        (ColorType::Grayscale, BitDepth::Eight, &[], &[]),
        (ColorType::Grayscale, BitDepth::Eight, &[], &trns_gray),
        (ColorType::Grayscale, BitDepth::Sixteen, &[], &[]),
        (ColorType::GrayscaleAlpha, BitDepth::Eight, &[], &[]),
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen, &[], &[]),
        (ColorType::Indexed, BitDepth::Eight, &palette, &[]),
        (
            ColorType::Indexed,
            BitDepth::Eight,
            &palette,
            &palette_alpha,
        ),
        (
            ColorType::Indexed,
            BitDepth::Two,
            &palette[..12],
            &palette_alpha[..3],
        ),
    ];
    let (width, height) = (13_usize, 7_usize);
    for (color, depth, palette, trns) in cases {
        let row_bytes = (width * color.samples() * depth as usize).div_ceil(8);
        let mut data = noise(row_bytes * height);
        // The first pixel is the transparent key when the layout has one.
        if color == ColorType::Rgb && depth == BitDepth::Eight {
            data[..3].copy_from_slice(&[7, 8, 9]);
        } else if color == ColorType::Rgb {
            data[..6].copy_from_slice(&trns_rgb);
        } else if color == ColorType::Grayscale && depth == BitDepth::Eight {
            data[0] = 1;
        }
        let png = encode_png((13, 7), (color, depth), &data, palette, trns);

        let expected = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("image crate decode")
            .into_rgba8()
            .into_raw();
        let decoded = decode(&png, &strict_asset_limits()).expect("stream decode");
        assert_eq!(decoded.reduction, None, "{color:?} {depth:?}");
        assert_eq!((decoded.width, decoded.height), (13, 7));
        assert_eq!(
            decoded.pixels,
            premultiplied(&expected),
            "{color:?} {depth:?}"
        );

        let limits = strict_asset_limits();
        let streamed = verify_png_stream(
            AssetStream::from_slice(&png),
            None,
            &limits,
            &RequestMemoryBudget::default(),
        )
        .expect("stream verify");
        let direct = verify_image_bytes(&png, None, &limits).expect("slice verify");
        assert_eq!(streamed, direct, "{color:?} {depth:?}");
    }
}

#[test]
fn encoded_size_over_the_cap_streams_within_a_budget_below_it() {
    let png = encode_rgba8((2_200, 2_000), &noise(2_200 * 2_000 * 4));
    assert!(png.len() > MAX_IMAGE_ENCODED_BYTES, "{}", png.len());
    let sha256 = hex::encode(Sha256::digest(&png));
    let limits = strict_asset_limits();
    let budget = RequestMemoryBudget::new(8 * MIB);
    let short_reads = || AssetStream {
        byte_len: png.len() as u64,
        reader: Box::new(ShortReads {
            data: &png,
            calls: 0,
        }),
    };

    let decoded = decode_png_stream(short_reads(), &limits, &budget).expect("short-read decode");
    assert_eq!((decoded.width, decoded.height), (1_100, 1_000));
    let whole = decode(&png, &limits).expect("slice decode");
    assert!(decoded.pixels == whole.pixels, "short reads changed pixels");
    drop(decoded);
    assert_eq!(budget.current_bytes(), 0);

    let snapshot = verify_png_stream(short_reads(), Some(&sha256), &limits, &budget)
        .expect("short-read verify");
    assert_eq!(snapshot.sha256, sha256);
    assert_eq!(snapshot.ext, "png");
    assert_eq!(
        (snapshot.width, snapshot.height),
        (Some(2_200), Some(2_000))
    );
    assert_eq!(snapshot.byte_len, png.len());
    let routed = verify_image_bytes_with_budget(&png, Some(&sha256), &limits, &budget)
        .expect("verify_image_bytes must stream an oversized PNG");
    assert_eq!(routed, snapshot);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn malformed_streams_are_validation_errors() {
    let png = encode_rgba8((9, 9), &noise(9 * 9 * 4));
    let len = png.len();
    let flipped = |index: usize| {
        let mut bytes = png.clone();
        bytes[index] ^= 0xFF;
        bytes
    };
    let cases = [
        ("empty", Vec::new()),
        ("truncated image data", png[..len - 20].to_vec()),
        ("IDAT CRC", flipped(len - 13)),
        ("IHDR CRC", flipped(30)),
    ];
    for (label, bytes) in &cases {
        for err in both_errors(label, || AssetStream::from_slice(bytes)) {
            assert!(matches!(err, DesignError::Validation(_)), "{label}: {err}");
        }
    }

    for byte_len in [len - 1, len + 1] {
        let label = format!("byte_len {byte_len} of {len}");
        let open = || AssetStream {
            byte_len: byte_len as u64,
            reader: Box::new(png.as_slice()),
        };
        for err in both_errors(&label, open) {
            assert!(matches!(err, DesignError::Validation(_)), "{label}: {err}");
        }
    }

    let budget = RequestMemoryBudget::default();
    for (expected, message) in [
        ("0".repeat(64), "asset SHA-256 mismatch"),
        ("A".repeat(64), "invalid expected SHA-256 digest"),
    ] {
        let err = verify_png_stream(
            AssetStream::from_slice(&png),
            Some(&expected),
            &strict_asset_limits(),
            &budget,
        )
        .expect_err(message);
        assert!(matches!(&err, DesignError::Validation(text) if text.contains(message)));
        assert_eq!(budget.current_bytes(), 0);
    }
}

#[test]
fn defects_outside_the_image_data_are_tolerated_like_in_memory() {
    let png = encode_rgba8((9, 9), &noise(9 * 9 * 4));
    let plain = decode(&png, &strict_asset_limits()).expect("plain");
    let mut bad_ancillary = chunk(b"teSt", b"ancillary");
    let last = bad_ancillary.len() - 1;
    bad_ancillary[last] ^= 0xFF;
    let mut bad_iend = png.clone();
    let last = bad_iend.len() - 1;
    bad_iend[last] ^= 0xFF;
    let cases = [
        ("IEND CRC", bad_iend),
        ("ancillary CRC", with_chunk(&png, &bad_ancillary)),
        ("trailing data", [png.as_slice(), &[0; 100_000]].concat()),
    ];
    for (label, bytes) in &cases {
        let limits = strict_asset_limits();
        let direct = verify_image_bytes(bytes, None, &limits).expect(label);
        let budget = RequestMemoryBudget::default();
        let streamed =
            verify_png_stream(AssetStream::from_slice(bytes), None, &limits, &budget).expect(label);
        assert_eq!(streamed, direct, "{label}");
        let decoded = decode(bytes, &limits).expect(label);
        assert_eq!(decoded.pixels, plain.pixels, "{label}");
    }
}

#[test]
fn source_reader_errors_are_never_swallowed() {
    let png = encode_rgba8((9, 9), &noise(9 * 9 * 4));
    let message = "archive member CRC32 mismatch";
    for kind in [
        ErrorKind::InvalidData,
        ErrorKind::UnexpectedEof,
        ErrorKind::Other,
    ] {
        for fail_at in [0, 40, png.len() / 2, png.len() - 1, png.len()] {
            let label = format!("{kind:?} after {fail_at} of {}", png.len());
            let open = || AssetStream {
                byte_len: png.len() as u64,
                reader: Box::new(FailsAfter {
                    data: &png[..fail_at],
                    failure: Some(io::Error::new(kind, message)),
                }),
            };
            for err in both_errors(&label, open) {
                assert!(err.to_string().contains(message), "{label}: {err}");
            }
        }
    }
}

#[test]
fn interlaced_png_is_rejected_explicitly() {
    let adam7 = |edge: u32| {
        let mut bytes = crafted_png_header(edge, edge);
        bytes[28] = 1;
        let crc = crc32fast::hash(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        bytes
    };
    let oversized = adam7(4_096);
    for err in both_errors("oversized adam7", || AssetStream::from_slice(&oversized)) {
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_IMAGE_DECODED_BYTES",
                actual: 67_108_864,
                max: 16_777_216,
            }
        ));
    }
    let small = adam7(16);
    for err in both_errors("small adam7", || AssetStream::from_slice(&small)) {
        assert!(
            matches!(&err, DesignError::UnsupportedFeature(text) if text.contains("Adam7")),
            "{err}"
        );
    }
}

#[test]
fn small_budgets_fail_closed_and_verify_needs_no_output() {
    let png = encode_rgba8((512, 512), &noise(512 * 512 * 4));
    let limits = strict_asset_limits();
    let is_budget_error = |err: &DesignError| {
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        )
    };

    let tiny = RequestMemoryBudget::new(1_024);
    let err =
        decode_png_stream(AssetStream::from_slice(&png), &limits, &tiny).expect_err("1 KiB budget");
    assert!(is_budget_error(&err), "{err}");
    let err = verify_png_stream(AssetStream::from_slice(&png), None, &limits, &tiny)
        .expect_err("1 KiB budget");
    assert!(is_budget_error(&err), "{err}");
    assert_eq!((tiny.peak_bytes(), tiny.current_bytes()), (0, 0));

    let scratch_only = RequestMemoryBudget::new(3 * MIB / 2);
    let err = decode_png_stream(AssetStream::from_slice(&png), &limits, &scratch_only)
        .expect_err("1.5 MiB holds the scratch but not the output");
    assert!(is_budget_error(&err), "{err}");
    assert_eq!(scratch_only.current_bytes(), 0);
    verify_png_stream(AssetStream::from_slice(&png), None, &limits, &scratch_only)
        .expect("verify holds no output");
    assert_eq!(scratch_only.current_bytes(), 0);
}

#[test]
fn metadata_is_bounded_and_text_is_skipped() {
    let png = encode_rgba8((9, 9), &noise(9 * 9 * 4));
    let plain = decode(&png, &strict_asset_limits()).expect("plain");
    for extra in [
        chunk(b"eXIf", &vec![7; 300 * 1024]),
        chunk(b"tEXt", &vec![b'x'; 2 * MIB]),
        chunk(b"iCCP", &vec![b'x'; 2 * MIB]),
    ] {
        let decoded = decode(&with_chunk(&png, &extra), &strict_asset_limits()).expect("metadata");
        assert_eq!(decoded.pixels, plain.pixels);
    }

    let huge = with_chunk(&png, &chunk(b"eXIf", &vec![7; 600 * 1024]));
    for err in both_errors("huge eXIf", || AssetStream::from_slice(&huge)) {
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "PNG_METADATA_BYTES",
                ..
            }
        ));
    }
}
