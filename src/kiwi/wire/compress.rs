use std::io::{Cursor, Read, Write};

use flate2::Compression;
use flate2::bufread::DeflateDecoder;
use flate2::write::DeflateEncoder;
use ruzstd::decoding::StreamingDecoder;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::zstd_preflight::{parse_zstd_frame_header, preflight_zstd_frame_blocks};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

pub const DEFLATE_ENCODE_SCRATCH_BYTES: usize = 384 * 1024;
pub const DEFLATE_INFLATE_SCRATCH_BYTES: usize = 96 * 1024;
pub const ZSTD_BLOCK_SCRATCH_BYTES: usize = 3 * 1024 * 1024;
pub const ZSTD_MAX_BLOCK_SIZE: usize = 128 * 1024;
pub const ZSTD_READ_CHUNK_BYTES: usize = 16 * 1024;

const ZSTD_SKIPPABLE_MIN: u32 = 0x184d_2a50;
const ZSTD_SKIPPABLE_MAX: u32 = 0x184d_2a5f;

pub fn zstd_decoder_peak_bytes(window_bytes: usize) -> usize {
    let max_ring_needed = window_bytes
        .saturating_add(ZSTD_READ_CHUNK_BYTES)
        .saturating_add(ZSTD_MAX_BLOCK_SIZE);
    let steady_ring_cap = max_ring_needed
        .max(1)
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    let prev_ring_cap = (steady_ring_cap / 2).saturating_add(1);
    steady_ring_cap
        .saturating_add(prev_ring_cap)
        .saturating_add(ZSTD_BLOCK_SCRATCH_BYTES)
}

fn budget_overflow(budget: &RequestMemoryBudget) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    }
}

struct BudgetedVecWriter<'a> {
    out: Vec<u8>,
    base: usize,
    budget: &'a RequestMemoryBudget,
    reservation: &'a mut MemoryReservation,
    limit_err: &'a mut Option<DesignError>,
}

impl Write for BudgetedVecWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.limit_err.is_some() {
            return Err(std::io::Error::other("request memory budget exceeded"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        if let Err(err) = append_budgeted_chunk(
            &mut self.out,
            buf,
            self.budget.limit_bytes(),
            self.base,
            self.budget,
            self.reservation,
        ) {
            *self.limit_err = Some(err);
            return Err(std::io::Error::other("request memory budget exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn reserve_additional(
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
    additional: usize,
) -> DesignResult<()> {
    if additional == 0 {
        return Ok(());
    }
    let next = reservation
        .bytes()
        .checked_add(additional)
        .ok_or_else(|| budget_overflow(budget))?;
    reservation.resize(next)
}

pub(crate) fn clone_slice_budgeted(
    slice: &[u8],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    reserve_additional(budget, reservation, slice.len())?;
    let mut out = Vec::new();
    out.reserve_exact(slice.len());
    out.extend_from_slice(slice);
    if out.capacity() > slice.len() {
        reserve_additional(budget, reservation, out.capacity() - slice.len())?;
    }
    Ok(out)
}

fn append_budgeted_chunk(
    out: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
    base: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let next_len = out.len().saturating_add(chunk.len());
    if next_len > out.capacity() {
        let current_cap = out.capacity();
        let max_allowed = max_bytes.min(current_cap.saturating_add(budget.remaining_bytes()));
        let mut target_cap = if next_len > max_allowed {
            next_len
        } else {
            current_cap.saturating_mul(2).max(next_len).min(max_allowed)
        };
        let next_reserved = base
            .checked_add(target_cap)
            .ok_or_else(|| budget_overflow(budget))?;
        if let Err(err) = reservation.resize(next_reserved) {
            if target_cap > next_len {
                let exact = base
                    .checked_add(next_len)
                    .ok_or_else(|| budget_overflow(budget))?;
                reservation.resize(exact)?;
                target_cap = next_len;
            } else {
                return Err(err);
            }
        }
        out.reserve_exact(target_cap.saturating_sub(out.len()));
        if out.capacity() > target_cap {
            let actual = base
                .checked_add(out.capacity())
                .ok_or_else(|| budget_overflow(budget))?;
            reservation.resize(actual)?;
        }
    }
    out.extend_from_slice(chunk);
    Ok(())
}

pub(crate) fn finalize_budgeted_vec(
    out: &mut Vec<u8>,
    base: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    out.shrink_to_fit();
    let final_reserved = base
        .checked_add(out.capacity())
        .ok_or_else(|| budget_overflow(budget))?;
    reservation.resize(final_reserved)
}

pub(crate) fn compress_raw_deflate_into_reservation(
    input: &[u8],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let base = reservation.bytes();
    let mut limit_err: Option<DesignError> = None;
    let result = (|| -> DesignResult<Vec<u8>> {
        let scratch = budget.try_reserve(DEFLATE_ENCODE_SCRATCH_BYTES)?;
        let mut encoder = DeflateEncoder::new(
            BudgetedVecWriter {
                out: Vec::new(),
                base,
                budget,
                reservation: &mut *reservation,
                limit_err: &mut limit_err,
            },
            Compression::new(6),
        );
        if let Err(io_err) = encoder.write_all(input) {
            drop(encoder);
            drop(scratch);
            if let Some(err) = limit_err.take() {
                return Err(err);
            }
            return Err(DesignError::Codec(format!(
                "deflate compression failed: {io_err}"
            )));
        }
        let finished = encoder.finish().map(|writer| writer.out);
        drop(scratch);
        let mut out = match finished {
            Ok(out) => out,
            Err(io_err) => {
                if let Some(err) = limit_err.take() {
                    return Err(err);
                }
                return Err(DesignError::Codec(format!(
                    "deflate finish failed: {io_err}"
                )));
            }
        };
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn compress_raw_deflate_with_budget(
    input: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    compress_raw_deflate_into_reservation(input, budget, &mut reservation)
}

pub fn compress_raw_deflate(input: &[u8]) -> DesignResult<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder
        .write_all(input)
        .map_err(|err| DesignError::Codec(format!("deflate compression failed: {err}")))?;
    encoder
        .finish()
        .map_err(|err| DesignError::Codec(format!("deflate finish failed: {err}")))
}

pub(crate) fn decompress_raw_deflate_into_reservation(
    input: &[u8],
    max_bytes: usize,
    limit_name: &'static str,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let base = reservation.bytes();
    let result = (|| -> DesignResult<Vec<u8>> {
        let scratch = budget.try_reserve(DEFLATE_INFLATE_SCRATCH_BYTES)?;
        let mut decoder = DeflateDecoder::new(input);
        let mut out = Vec::new();
        let mut chunk = [0_u8; ZSTD_READ_CHUNK_BYTES];
        loop {
            let n = decoder.read(&mut chunk).map_err(|err| {
                DesignError::Codec(format!("deflate decompression failed: {err}"))
            })?;
            if n == 0 {
                break;
            }
            let next_len = out.len().saturating_add(n);
            if next_len > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: limit_name,
                    actual: next_len as u64,
                    max: max_bytes as u64,
                });
            }
            append_budgeted_chunk(&mut out, &chunk[..n], max_bytes, base, budget, reservation)?;
        }
        drop(decoder);
        drop(scratch);
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn decompress_raw_deflate_with_budget(
    input: &[u8],
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    decompress_raw_deflate_into_reservation(
        input,
        max_bytes,
        "MAX_KIWI_DECOMPRESSED_BYTES",
        budget,
        &mut reservation,
    )
}

pub fn decompress_raw_deflate_with_limits(
    input: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    decompress_raw_deflate_with_budget(input, limits.max_kiwi_decompressed_bytes, budget)
}

pub fn decompress_raw_deflate(
    input: &[u8],
    max_bytes: usize,
    limit_name: &'static str,
) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let mut reservation = budget.try_reserve(0)?;
    decompress_raw_deflate_into_reservation(input, max_bytes, limit_name, &budget, &mut reservation)
}

pub fn validate_zstd_frame_header(
    input: &[u8],
    max_window: usize,
    max_output: usize,
) -> DesignResult<()> {
    parse_zstd_frame_header(input, max_window, max_output).map(|_| ())
}

pub(crate) fn decompress_zstd_into_reservation(
    input: &[u8],
    max_window: usize,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    if input.is_empty() {
        return Err(DesignError::Codec("empty Zstd input".to_owned()));
    }
    let base = reservation.bytes();
    let result = (|| -> DesignResult<Vec<u8>> {
        let mut out = Vec::new();
        let mut offset = 0_usize;
        let mut chunk = [0_u8; ZSTD_READ_CHUNK_BYTES];
        while offset < input.len() {
            let rem = &input[offset..];
            if rem.len() >= 8 {
                let magic = u32::from_le_bytes([rem[0], rem[1], rem[2], rem[3]]);
                if (ZSTD_SKIPPABLE_MIN..=ZSTD_SKIPPABLE_MAX).contains(&magic) {
                    let skip_len = u32::from_le_bytes([rem[4], rem[5], rem[6], rem[7]]) as usize;
                    let next = offset
                        .checked_add(8)
                        .and_then(|v| v.checked_add(skip_len))
                        .ok_or_else(|| {
                            DesignError::Codec("Zstd skippable frame overflow".to_owned())
                        })?;
                    if next > input.len() {
                        return Err(DesignError::Codec(
                            "truncated Zstd skippable frame".to_owned(),
                        ));
                    }
                    offset = next;
                    continue;
                }
            }
            let remaining_cap = max_bytes.saturating_sub(out.len());
            let summary = preflight_zstd_frame_blocks(rem, max_window, remaining_cap)?;
            let projected_out = out.len().saturating_add(summary.exact_decoded_bytes);
            if projected_out > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                    actual: projected_out as u64,
                    max: max_bytes as u64,
                });
            }
            let decoder_res = budget.try_reserve(zstd_decoder_peak_bytes(summary.window_bytes))?;
            let needed = summary
                .exact_decoded_bytes
                .saturating_sub(out.capacity().saturating_sub(out.len()));
            let projected_budget = budget.current_bytes().saturating_add(needed);
            if projected_budget > budget.limit_bytes() {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: projected_budget as u64,
                    max: budget.limit_bytes() as u64,
                });
            }
            let mut frame_cursor = Cursor::new(&rem[..summary.frame_bytes]);
            let mut decoder = StreamingDecoder::new(&mut frame_cursor)
                .map_err(|err| DesignError::Codec(format!("Zstd decoder init failed: {err}")))?;
            let mut frame_decoded = 0_usize;
            loop {
                let n = decoder.read(&mut chunk).map_err(|err| {
                    DesignError::Codec(format!("Zstd decompression failed: {err}"))
                })?;
                if n == 0 {
                    break;
                }
                let next_len = out.len().saturating_add(n);
                if next_len > max_bytes {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                        actual: next_len as u64,
                        max: max_bytes as u64,
                    });
                }
                append_budgeted_chunk(&mut out, &chunk[..n], max_bytes, base, budget, reservation)?;
                frame_decoded = frame_decoded.saturating_add(n);
            }
            drop(decoder);
            drop(decoder_res);
            if frame_decoded != summary.exact_decoded_bytes {
                return Err(DesignError::Codec(format!(
                    "Zstd decoded length {frame_decoded} != preflight {}",
                    summary.exact_decoded_bytes
                )));
            }
            offset += summary.frame_bytes;
        }
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn decompress_zstd_with_budget(
    input: &[u8],
    max_window: usize,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    decompress_zstd_into_reservation(input, max_window, max_bytes, budget, &mut reservation)
}

pub fn decompress_zstd_with_limits(
    input: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    decompress_zstd_with_budget(
        input,
        limits.max_zstd_window_bytes,
        limits.max_kiwi_decompressed_bytes,
        budget,
    )
}

pub fn decompress_zstd(input: &[u8], max_window: usize, max_bytes: usize) -> DesignResult<Vec<u8>> {
    decompress_zstd_with_budget(
        input,
        max_window,
        max_bytes,
        &RequestMemoryBudget::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zstd_frame_header(window_desc: u8) -> Vec<u8> {
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, window_desc]
    }

    fn push_block(out: &mut Vec<u8>, last: bool, btype: u8, size: u32, payload: &[u8]) {
        let hdr = u32::from(last) | (u32::from(btype) << 1) | (size << 3);
        out.extend_from_slice(&hdr.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
    }

    fn comp_lit_hdr(ls_type: u8, regen: u32, comp: u32) -> [u8; 3] {
        [
            (((regen & 0xf) << 4) as u8) | (ls_type & 0x3),
            (((regen >> 4) & 0x3f) as u8) | (((comp & 0x3) << 6) as u8),
            (comp >> 2) as u8,
        ]
    }

    #[test]
    #[allow(clippy::reserve_after_initialization)]
    fn vec_relocation_overlap_and_peak_accounting() {
        let mut seqs: Vec<[u32; 3]> = Vec::new();
        seqs.reserve(43_689);
        let c1 = seqs.capacity();
        seqs.clear();
        seqs.reserve(43_690);
        let c2 = seqs.capacity();
        let mut buf: Vec<u8> = Vec::new();
        buf.reserve(131_071);
        let b1 = buf.capacity();
        buf.clear();
        buf.reserve(131_072);
        let b2 = buf.capacity();
        let measured = (c1 + c2) * std::mem::size_of::<[u32; 3]>() + 2 * (b1 + b2) + 135_168;
        assert!(measured <= ZSTD_BLOCK_SCRATCH_BYTES, "measured {measured}");
        assert_eq!(zstd_decoder_peak_bytes(2 * 1024 * 1024), 9_437_186);
        assert_eq!(zstd_decoder_peak_bytes(4 * 1024 * 1024), 15_728_642);

        let payload = b"akort-design deflate scratch accounting probe payload";
        let tight_enc = RequestMemoryBudget::new(DEFLATE_ENCODE_SCRATCH_BYTES - 1);
        assert!(matches!(
            compress_raw_deflate_with_budget(payload, &tight_enc),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        let enc_budget = RequestMemoryBudget::new(DEFLATE_ENCODE_SCRATCH_BYTES + 4096);
        let deflated = compress_raw_deflate_with_budget(payload, &enc_budget).unwrap();
        assert!(
            enc_budget.peak_bytes() >= DEFLATE_ENCODE_SCRATCH_BYTES
                && enc_budget.current_bytes() == 0
        );

        let tight_dec = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES - 1);
        assert!(matches!(
            decompress_raw_deflate_with_budget(&deflated, 4096, &tight_dec),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        let dec_budget = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES + 4096);
        let inflated = decompress_raw_deflate_with_budget(&deflated, 4096, &dec_budget).unwrap();
        assert_eq!(inflated, payload);
        assert!(
            dec_budget.peak_bytes() >= DEFLATE_INFLATE_SCRATCH_BYTES
                && dec_budget.current_bytes() == 0
        );
    }

    #[test]
    fn header_only_truncated_zstd_rejected_pre_growth() {
        let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x10];
        let budget = RequestMemoryBudget::new(1024 * 1024);
        assert!(matches!(
            decompress_zstd_with_budget(&frame, 1024 * 1024, 1024 * 1024, &budget),
            Err(DesignError::Codec(_))
        ));
        assert_eq!(budget.peak_bytes(), 0);
        assert!(validate_zstd_frame_header(&frame, 1024 * 1024, 1024 * 1024).is_ok());
    }

    #[test]
    fn malformed_zstd_frames_rejected_pre_growth() {
        let assert_codec_zero_peak = |frame: &[u8]| {
            let b = RequestMemoryBudget::new(32 * 1024 * 1024);
            assert!(matches!(
                decompress_zstd_with_budget(frame, 2 * 1024 * 1024, 2 * 1024 * 1024, &b),
                Err(DesignError::Codec(_))
            ));
            assert_eq!(b.peak_bytes(), 0);
        };
        let mut ml_frame = zstd_frame_header(0x50);
        let ml_body: [u8; 13] = [0x10, b'A', b'A', 2, 0x54, 1, 2, 52, 0, 0, 0, 0, 0x10];
        push_block(&mut ml_frame, true, 2, ml_body.len() as u32, &ml_body);
        assert_codec_zero_peak(&ml_frame);

        let mut lit_frame = zstd_frame_header(0x50);
        let lit_body = [0x0d, 0xd4, 0x30, b'X', 0x00];
        push_block(&mut lit_frame, true, 2, lit_body.len() as u32, &lit_body);
        assert_codec_zero_peak(&lit_frame);

        let mut seq_frame = zstd_frame_header(0x50);
        let seq_body = [0x00, 0xff, 0x50, 0x44, 0x54];
        push_block(&mut seq_frame, true, 2, seq_body.len() as u32, &seq_body);
        assert_codec_zero_peak(&seq_frame);

        let mut huff_comp = zstd_frame_header(0x50);
        let mut hc_body = comp_lit_hdr(2, 4, 5).to_vec();
        hc_body.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 0x00]);
        push_block(&mut huff_comp, true, 2, hc_body.len() as u32, &hc_body);
        assert_codec_zero_peak(&huff_comp);

        let mut huff_treeless = zstd_frame_header(0x50);
        let mut blk1 = comp_lit_hdr(2, 16, 5).to_vec();
        blk1.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 0x00]);
        push_block(&mut huff_treeless, false, 2, blk1.len() as u32, &blk1);
        let mut blk2 = comp_lit_hdr(3, 4, 3).to_vec();
        blk2.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
        push_block(&mut huff_treeless, true, 2, blk2.len() as u32, &blk2);
        assert_codec_zero_peak(&huff_treeless);

        let mut single = zstd_frame_header(0x50);
        let mut zero_seq = vec![16 << 3];
        zero_seq.extend_from_slice(&[b'a'; 16]);
        zero_seq.push(0x00);
        push_block(&mut single, true, 2, zero_seq.len() as u32, &zero_seq);
        let b6a = RequestMemoryBudget::new(32 * 1024 * 1024);
        assert!(matches!(
            decompress_zstd_with_budget(&single, 2 * 1024 * 1024, 8, &b6a),
            Err(DesignError::LimitExceeded {
                limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                ..
            })
        ));
        assert_eq!(b6a.peak_bytes(), 0);
        let mut concat = single.clone();
        concat.extend_from_slice(&single);
        let b6b = RequestMemoryBudget::new(32 * 1024 * 1024);
        assert!(matches!(
            decompress_zstd_with_budget(&concat, 2 * 1024 * 1024, 24, &b6b),
            Err(DesignError::LimitExceeded {
                limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                ..
            })
        ));
    }

    #[test]
    fn valid_zstd_frames_decode_identically() {
        let mut frame = zstd_frame_header(0x50);
        push_block(&mut frame, false, 0, 6, b"hello ");
        push_block(&mut frame, false, 1, 4, b"!");
        let mut b1 = comp_lit_hdr(2, 16, 5).to_vec();
        b1.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 1, 0x54, 1, 2, 0, 0x04]);
        push_block(&mut frame, false, 2, b1.len() as u32, &b1);
        let mut b2 = comp_lit_hdr(3, 8, 2).to_vec();
        b2.extend_from_slice(&[0xff, 0x01, 1, 0xfc, 0x04]);
        push_block(&mut frame, false, 2, b2.len() as u32, &b2);
        let b3 = [4 << 3, b'a', b'b', b'c', b'd', 1, 0x00, 0x00, 0x00, 0x02];
        push_block(&mut frame, false, 2, b3.len() as u32, &b3);
        let b4 = [2 << 3, b'y', b'z', 1, 0x58, 1, 2, 0x10, 0x3f, 0x80];
        push_block(&mut frame, true, 2, b4.len() as u32, &b4);
        let mut stream = frame;
        let mut frame2 = zstd_frame_header(0x50);
        push_block(&mut frame2, true, 0, 3, b"END");
        stream.extend_from_slice(&frame2);

        let mut expected = Vec::new();
        expected.extend_from_slice(b"hello !!!!");
        expected.extend_from_slice(&[0x00; 19]);
        expected.extend_from_slice(&[0x01; 14]);
        expected.extend_from_slice(b"abcdyyyyzEND");

        let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
        let decoded =
            decompress_zstd_with_budget(&stream, 2 * 1024 * 1024, 1024 * 1024, &budget).unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(budget.current_bytes(), 0);
        assert!(budget.peak_bytes() >= zstd_decoder_peak_bytes(1024 * 1024));
    }
}
