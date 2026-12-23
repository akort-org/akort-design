//! Splits a fig-kiwi container and streams its message, so the decompressed message is never held whole.
use std::io::{self, Read};

use flate2::bufread::DeflateDecoder;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::io_from_design;
use crate::kiwi::wire::compress::{
    DEFLATE_INFLATE_SCRATCH_BYTES, ZSTD_READ_CHUNK_BYTES, decompress_raw_deflate_into_reservation,
    zstd_decoder_peak_bytes,
};
use crate::kiwi::wire::zstd_preflight::preflight_zstd_frame_blocks;
use crate::kiwi::wire::{FigContainerKind, codec_err, is_zstd_compressed, split_container_chunks};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

const MESSAGE_LIMIT: &str = "MAX_KIWI_DECOMPRESSED_BYTES";
const ZSTD_SKIPPABLE_MIN: u32 = 0x184d_2a50;
const ZSTD_SKIPPABLE_MAX: u32 = 0x184d_2a5f;

/// A container with its schema inflated and its message still compressed.
#[derive(Debug)]
pub(crate) struct SplitFigContainer<'a> {
    pub(crate) kind: FigContainerKind,
    pub(crate) version: u32,
    pub(crate) schema_deflated: &'a [u8],
    pub(crate) schema_raw: Vec<u8>,
    pub(crate) data: KiwiDataChunk<'a>,
    /// Covers `schema_raw`.
    pub(crate) reservation: MemoryReservation,
}

/// Preflights the message before inflating the schema, so a refused message costs no budget.
pub(crate) fn split_fig_container<'a>(
    bytes: &'a [u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<SplitFigContainer<'a>> {
    let chunks = split_container_chunks(bytes, limits)?;
    let data = KiwiDataChunk::preflight(chunks.data, limits)?;
    let mut reservation = budget.try_reserve(0)?;
    let schema_raw = decompress_raw_deflate_into_reservation(
        chunks.schema,
        limits.max_kiwi_decompressed_bytes,
        MESSAGE_LIMIT,
        budget,
        &mut reservation,
    )?;
    Ok(SplitFigContainer {
        kind: chunks.kind,
        version: chunks.version,
        schema_deflated: chunks.schema,
        schema_raw,
        data,
        reservation,
    })
}

/// The compressed message, preflighted once and opened once per pass.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KiwiDataChunk<'a> {
    bytes: &'a [u8],
    codec: DataCodec,
}

#[derive(Debug, Clone, Copy)]
enum DataCodec {
    /// `window_bytes` is the largest window of any frame.
    Zstd {
        decoded_bytes: usize,
        window_bytes: usize,
    },
    Deflate,
}

impl<'a> KiwiDataChunk<'a> {
    /// Checks all zstd frames without decoding; deflate has no preflight, so its consumer must enforce `max_kiwi_scan_bytes`.
    pub(crate) fn preflight(bytes: &'a [u8], limits: &DesignLimits) -> DesignResult<Self> {
        let codec = if is_zstd_compressed(bytes) {
            preflight_zstd(bytes, limits)?
        } else {
            DataCodec::Deflate
        };
        Ok(Self { bytes, codec })
    }

    /// Exact message size; `None` for deflate, whose size is unknown until it is decoded.
    pub(crate) fn decoded_bytes(&self) -> Option<usize> {
        match self.codec {
            DataCodec::Zstd { decoded_bytes, .. } => Some(decoded_bytes),
            DataCodec::Deflate => None,
        }
    }

    /// Starts from the first byte of the message; the reader keeps its decoder scratch charged to `budget`.
    pub(crate) fn open(&self, budget: &RequestMemoryBudget) -> DesignResult<KiwiDataReader<'a>> {
        let (state, scratch) = match self.codec {
            DataCodec::Zstd {
                decoded_bytes,
                window_bytes,
            } => {
                let scratch = budget.try_reserve(zstd_decoder_peak_bytes(window_bytes))?;
                let frames = ZstdFrames {
                    rest: self.bytes,
                    frame: None,
                    produced: 0,
                    expected: decoded_bytes,
                };
                (ReadState::Zstd(Box::new(frames)), scratch)
            }
            DataCodec::Deflate => {
                let scratch = budget.try_reserve(DEFLATE_INFLATE_SCRATCH_BYTES)?;
                (ReadState::Deflate(DeflateDecoder::new(self.bytes)), scratch)
            }
        };
        Ok(KiwiDataReader {
            state,
            _scratch: scratch,
        })
    }
}

fn preflight_zstd(bytes: &[u8], limits: &DesignLimits) -> DesignResult<DataCodec> {
    let cap = limits.max_kiwi_scan_bytes;
    let (mut rest, mut decoded_bytes, mut window_bytes) = (bytes, 0_usize, 0_usize);
    while !rest.is_empty() {
        if let Some(len) = skippable_frame_len(rest).map_err(codec_err)? {
            rest = &rest[len..];
            continue;
        }
        let frame = preflight_zstd_frame_blocks(
            rest,
            limits.max_zstd_window_bytes,
            cap.saturating_sub(decoded_bytes),
        )
        .map_err(|err| whole_message_limit(err, decoded_bytes, cap))?;
        decoded_bytes = decoded_bytes.saturating_add(frame.exact_decoded_bytes);
        window_bytes = window_bytes.max(frame.window_bytes);
        rest = &rest[frame.frame_bytes..];
    }
    Ok(DataCodec::Zstd {
        decoded_bytes,
        window_bytes,
    })
}

/// The frame preflight sees only its own frame and the room left; report the message and the full cap.
fn whole_message_limit(err: DesignError, decoded_before: usize, cap: usize) -> DesignError {
    match err {
        DesignError::LimitExceeded {
            limit: MESSAGE_LIMIT,
            actual,
            ..
        } => DesignError::LimitExceeded {
            limit: MESSAGE_LIMIT,
            actual: actual.saturating_add(decoded_before as u64),
            max: cap as u64,
        },
        other => other,
    }
}

/// Whole length of the skippable frame that starts `input`, or `None` if another frame starts there.
fn skippable_frame_len(input: &[u8]) -> Result<Option<usize>, &'static str> {
    let Some(&[m0, m1, m2, m3, l0, l1, l2, l3]) = input.first_chunk::<8>() else {
        return Ok(None);
    };
    let magic = u32::from_le_bytes([m0, m1, m2, m3]);
    if !(ZSTD_SKIPPABLE_MIN..=ZSTD_SKIPPABLE_MAX).contains(&magic) {
        return Ok(None);
    }
    let len = (u32::from_le_bytes([l0, l1, l2, l3]) as usize)
        .checked_add(8)
        .ok_or("Zstd skippable frame overflow")?;
    if len > input.len() {
        return Err("truncated Zstd skippable frame");
    }
    Ok(Some(len))
}

/// Streams the decompressed message; errors are `DesignError::Codec` inside `io::Error`, see `design_from_io`.
pub(crate) struct KiwiDataReader<'a> {
    state: ReadState<'a>,
    /// Declared after `state`, so the decoder is freed before its bytes are released.
    _scratch: MemoryReservation,
}

enum ReadState<'a> {
    Zstd(Box<ZstdFrames<'a>>),
    Deflate(DeflateDecoder<&'a [u8]>),
    Done,
    /// Repeats the error, so a retry cannot take a broken message for a finished one.
    Failed(String),
}

impl Read for KiwiDataReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // ruzstd buffers as much as is asked for; `zstd_decoder_peak_bytes` allows only this much.
        let want = buf.len().min(ZSTD_READ_CHUNK_BYTES);
        let chunk = &mut buf[..want];
        let result = match &mut self.state {
            ReadState::Zstd(frames) => frames.read_chunk(chunk),
            ReadState::Deflate(decoder) => decoder
                .read(chunk)
                .map_err(|err| format!("deflate decompression failed: {err}")),
            ReadState::Done => Ok(0),
            ReadState::Failed(message) => Err(message.clone()),
        };
        match result {
            Ok(0) => {
                self.state = ReadState::Done;
                Ok(0)
            }
            Ok(read_n) => Ok(read_n),
            Err(message) => {
                self.state = ReadState::Failed(message.clone());
                Err(io_from_design(DesignError::Codec(message)))
            }
        }
    }
}

struct ZstdFrames<'a> {
    /// Input from the next frame on; stale while `frame` is open, which then owns the position.
    rest: &'a [u8],
    frame: Option<StreamingDecoder<&'a [u8], FrameDecoder>>,
    produced: usize,
    expected: usize,
}

impl ZstdFrames<'_> {
    /// `chunk` must not be empty; `Ok(0)` is the end of the last frame, never of an empty one.
    fn read_chunk(&mut self, chunk: &mut [u8]) -> Result<usize, String> {
        loop {
            let Some(decoder) = self.frame.as_mut() else {
                if self.open_next_frame()? {
                    continue;
                }
                if self.produced != self.expected {
                    return Err(format!(
                        "Zstd decoded length {} != preflight {}",
                        self.produced, self.expected
                    ));
                }
                return Ok(0);
            };
            let read_n = decoder
                .read(chunk)
                .map_err(|err| format!("Zstd decompression failed: {err}"))?;
            if read_n > 0 {
                self.produced = self.produced.saturating_add(read_n);
                return Ok(read_n);
            }
            // The scratch reservation covers one decoder: this one is freed before the next is made.
            if let Some(finished) = self.frame.take() {
                self.rest = finished.into_inner();
            }
        }
    }

    /// False when no frame is left.
    fn open_next_frame(&mut self) -> Result<bool, String> {
        while !self.rest.is_empty() {
            if let Some(len) = skippable_frame_len(self.rest)? {
                self.rest = &self.rest[len..];
                continue;
            }
            let decoder = StreamingDecoder::new(self.rest)
                .map_err(|err| format!("Zstd decoder init failed: {err}"))?;
            self.frame = Some(decoder);
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_section::design_from_io;
    use crate::kiwi::wire::{
        ZSTD_MAGIC, compress_raw_deflate, decompress_raw_deflate, decompress_zstd_with_budget,
        encode_fig_container,
    };

    const MIB: usize = 1024 * 1024;
    const MAX_BLOCK: u32 = 128 * 1024;
    const WINDOW_1_MIB: u8 = 0x50;
    const WINDOW_16_MIB: u8 = 0x70;
    const RAW: u8 = 0;
    const RLE: u8 = 1;
    const SCHEMA: &[u8] = b"schema bytes";

    fn frame_header(descriptor: u8, next: u8) -> Vec<u8> {
        let mut out = ZSTD_MAGIC.to_vec();
        out.extend_from_slice(&[descriptor, next]);
        out
    }

    fn push_block(out: &mut Vec<u8>, last: bool, kind: u8, size: u32, payload: &[u8]) {
        let header = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        out.extend_from_slice(&header.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
    }

    /// One frame of `full_blocks` 128 KiB blocks, each repeating its own byte, then `tail`.
    fn rle_frame(window: u8, full_blocks: usize, tail: &[u8]) -> Vec<u8> {
        let mut out = frame_header(0x00, window);
        for block in 0..full_blocks {
            push_block(&mut out, false, RLE, MAX_BLOCK, &[(block % 251) as u8]);
        }
        push_block(&mut out, true, RAW, tail.len() as u32, tail);
        out
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut out = (ZSTD_SKIPPABLE_MIN + 3).to_le_bytes().to_vec();
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// No content, but a checksum: XXH64 of nothing, low four bytes.
    fn empty_frame() -> Vec<u8> {
        let mut out = frame_header(0x04, WINDOW_1_MIB);
        push_block(&mut out, true, RAW, 0, b"");
        out.extend_from_slice(&0x51d8_e999_u32.to_le_bytes());
        out
    }

    fn container(data: &[u8]) -> Vec<u8> {
        let schema = compress_raw_deflate(SCHEMA).unwrap();
        let mut out = b"fig-kiwi".to_vec();
        out.extend_from_slice(&101_u32.to_le_bytes());
        for chunk in [schema.as_slice(), data] {
            out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        out
    }

    fn split_err(data: &[u8]) -> (DesignError, RequestMemoryBudget) {
        let budget = RequestMemoryBudget::default();
        let err =
            split_fig_container(&container(data), &budget, &DesignLimits::default()).unwrap_err();
        (err, budget)
    }

    #[track_caller]
    fn assert_limit(err: &DesignError, want: (&str, usize, usize)) {
        let DesignError::LimitExceeded { limit, actual, max } = err else {
            panic!("expected LimitExceeded, got {err:?}");
        };
        assert_eq!(
            (*limit, *actual, *max),
            (want.0, want.1 as u64, want.2 as u64)
        );
    }

    #[test]
    fn message_over_the_scan_cap_is_refused_before_any_memory_is_charged() {
        let one_frame = rle_frame(WINDOW_1_MIB, 512, b"x");
        let mut two_frames = rle_frame(WINDOW_1_MIB, 512, b"");
        two_frames.extend_from_slice(&rle_frame(WINDOW_1_MIB, 0, b"x"));
        for data in [one_frame, two_frames] {
            let (err, budget) = split_err(&data);
            assert_limit(&err, (MESSAGE_LIMIT, 64 * MIB + 1, 64 * MIB));
            assert_eq!(budget.peak_bytes(), 0);
        }
    }

    #[test]
    fn message_exactly_at_the_scan_cap_is_accepted() {
        let data = rle_frame(WINDOW_1_MIB, 512, b"");
        let bytes = container(&data);
        let budget = RequestMemoryBudget::default();
        let split = split_fig_container(&bytes, &budget, &DesignLimits::default()).unwrap();
        assert_eq!(split.data.decoded_bytes(), Some(64 * MIB));
        assert_eq!(split.schema_raw, SCHEMA);
    }

    #[test]
    fn the_scan_cap_not_the_resident_cap_bounds_the_message() {
        let limits = DesignLimits {
            max_kiwi_decompressed_bytes: MIB,
            max_kiwi_scan_bytes: 4 * MIB,
            ..DesignLimits::default()
        };
        let fits = rle_frame(WINDOW_1_MIB, 32, b"");
        let chunk = KiwiDataChunk::preflight(&fits, &limits).unwrap();
        assert_eq!(chunk.decoded_bytes(), Some(4 * MIB));
        let over = rle_frame(WINDOW_1_MIB, 32, b"x");
        let err = KiwiDataChunk::preflight(&over, &limits).unwrap_err();
        assert_limit(&err, (MESSAGE_LIMIT, 4 * MIB + 1, 4 * MIB));
    }

    #[test]
    fn window_over_the_cap_is_refused_before_any_memory_is_charged() {
        let (err, budget) = split_err(&rle_frame(WINDOW_16_MIB, 0, b"x"));
        assert_limit(&err, ("MAX_ZSTD_WINDOW_BYTES", 16 * MIB, 8 * MIB));
        assert_eq!(budget.peak_bytes(), 0);
    }

    #[test]
    fn frames_stream_the_same_bytes_as_the_whole_decode_on_every_pass() {
        let mut single_segment = frame_header(0x20, 3);
        push_block(&mut single_segment, true, RAW, 3, b"END");
        let data = [
            empty_frame(),
            skippable(b"ignored"),
            rle_frame(WINDOW_1_MIB, 12, b"tail"),
            skippable(b""),
            empty_frame(),
            empty_frame(),
            single_segment,
            skippable(b"last"),
        ]
        .concat();
        let limits = DesignLimits::default();
        let budget = RequestMemoryBudget::default();
        let expected = decompress_zstd_with_budget(
            &data,
            limits.max_zstd_window_bytes,
            limits.max_kiwi_scan_bytes,
            &budget,
        )
        .unwrap();
        assert_eq!(expected.len(), 12 * MAX_BLOCK as usize + 7);

        let chunk = KiwiDataChunk::preflight(&data, &limits).unwrap();
        assert_eq!(chunk.decoded_bytes(), Some(expected.len()));
        let mut first = Vec::new();
        chunk
            .open(&budget)
            .unwrap()
            .read_to_end(&mut first)
            .unwrap();
        assert!(first == expected, "first pass differs");

        let mut reader = chunk.open(&budget).unwrap();
        let (mut second, mut small) = (Vec::new(), [0_u8; 1000]);
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        loop {
            let read_n = reader.read(&mut small).unwrap();
            if read_n == 0 {
                break;
            }
            second.extend_from_slice(&small[..read_n]);
        }
        assert!(second == expected, "second pass differs");
        assert_eq!(reader.read(&mut small).unwrap(), 0);
    }

    #[test]
    fn streaming_charges_only_the_decoder_scratch_whatever_the_buffer_size() {
        let data = rle_frame(WINDOW_1_MIB, 24, b"tail");
        let chunk = KiwiDataChunk::preflight(&data, &DesignLimits::default()).unwrap();
        let scratch = zstd_decoder_peak_bytes(MIB);
        assert!(chunk.open(&RequestMemoryBudget::new(scratch - 1)).is_err());

        let budget = RequestMemoryBudget::new(scratch);
        let mut reader = chunk.open(&budget).unwrap();
        let (mut large, mut total) = (vec![0_u8; 2 * MIB], 0_usize);
        loop {
            let read_n = reader.read(&mut large).unwrap();
            assert!(read_n <= ZSTD_READ_CHUNK_BYTES, "read {read_n} bytes");
            assert_eq!(budget.current_bytes(), scratch);
            if read_n == 0 {
                break;
            }
            total += read_n;
        }
        assert_eq!(Some(total), chunk.decoded_bytes());
        drop(reader);
        assert_eq!((budget.peak_bytes(), budget.current_bytes()), (scratch, 0));
    }

    #[test]
    fn deflate_container_round_trips() {
        let message: Vec<u8> = (0..100_000_u32).flat_map(u32::to_le_bytes).collect();
        let bytes = encode_fig_container(FigContainerKind::Slides, 77, SCHEMA, &message).unwrap();
        let budget = RequestMemoryBudget::default();
        let split = split_fig_container(&bytes, &budget, &DesignLimits::default()).unwrap();
        assert_eq!((split.kind, split.version), (FigContainerKind::Slides, 77));
        assert_eq!(split.schema_raw, SCHEMA);
        let schema = decompress_raw_deflate(split.schema_deflated, 1024, MESSAGE_LIMIT).unwrap();
        assert_eq!(schema, SCHEMA);
        assert_eq!(split.data.decoded_bytes(), None);

        let held = budget.current_bytes();
        assert_eq!(held, split.reservation.bytes());
        let mut reader = split.data.open(&budget).unwrap();
        assert_eq!(budget.current_bytes(), held + DEFLATE_INFLATE_SCRATCH_BYTES);
        let mut decoded = Vec::new();
        reader.read_to_end(&mut decoded).unwrap();
        assert!(decoded == message, "message differs");
        assert_eq!(reader.read(&mut [0_u8; 8]).unwrap(), 0);
        drop(reader);
        drop(split);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn truncated_zstd_is_refused_before_any_memory_is_charged() {
        let whole = rle_frame(WINDOW_1_MIB, 2, b"tail");
        let mut cut_skippable = whole.clone();
        cut_skippable.extend_from_slice(&skippable(b"payload")[..10]);
        for data in [&whole[..whole.len() - 1], cut_skippable.as_slice()] {
            let (err, budget) = split_err(data);
            assert!(matches!(err, DesignError::Codec(_)), "{err:?}");
            assert_eq!(budget.peak_bytes(), 0);
        }
    }

    #[test]
    fn corrupt_deflate_is_a_codec_error_on_every_read() {
        let bytes = container(&[0xff; 16]);
        let budget = RequestMemoryBudget::default();
        let split = split_fig_container(&bytes, &budget, &DesignLimits::default()).unwrap();
        let mut reader = split.data.open(&budget).unwrap();
        for _ in 0..2 {
            let err = design_from_io(reader.read(&mut [0_u8; 64]).unwrap_err());
            assert!(
                matches!(&err, DesignError::Codec(msg) if msg.starts_with("deflate decompression failed: ")),
                "{err:?}"
            );
        }
    }

    #[test]
    fn broken_container_framing_is_refused() {
        let whole = container(&rle_frame(WINDOW_1_MIB, 0, b"x"));
        let schema_len = compress_raw_deflate(SCHEMA).unwrap().len();
        let cases = [
            (&whole[..11], "shorter than 12-byte header"),
            (&whole[..14], "truncated chunk length"),
            (&whole[..whole.len() - 1], "truncated fig-kiwi chunk"),
            (&whole[..16 + schema_len], "at least 2 chunks, found 1"),
        ];
        for (bytes, want) in cases {
            let budget = RequestMemoryBudget::default();
            let err = split_fig_container(bytes, &budget, &DesignLimits::default()).unwrap_err();
            assert!(
                matches!(&err, DesignError::Codec(msg) if msg.contains(want)),
                "{want}: {err:?}"
            );
            assert_eq!(budget.peak_bytes(), 0);
        }
    }
}
