use crate::error::{DesignError, DesignResult};

use super::{PreflightFseTable, codec_err, highest_bit_set};

const MAX_HUFF_BITS: u8 = 11;
const HUFF_TABLE_LEN: usize = 1 << MAX_HUFF_BITS;
const MAX_EXPLICIT_WEIGHTS: usize = 255;

pub(super) struct BitReaderReversed<'a> {
    index: usize,
    bits_consumed: u8,
    extra_bits: usize,
    source: &'a [u8],
    bit_container: u64,
}

impl<'a> BitReaderReversed<'a> {
    pub(super) fn new(source: &'a [u8]) -> Self {
        Self {
            index: source.len(),
            bits_consumed: 64,
            extra_bits: 0,
            source,
            bit_container: 0,
        }
    }

    pub(super) fn bits_remaining(&self) -> isize {
        self.index as isize * 8 + (64 - isize::from(self.bits_consumed)) - self.extra_bits as isize
    }

    fn refill(&mut self) {
        let bytes_consumed = usize::from(self.bits_consumed) / 8;
        if bytes_consumed == 0 {
            return;
        }
        if self.index >= bytes_consumed {
            self.index -= bytes_consumed;
            self.bits_consumed &= 7;
            let mut buf = [0_u8; 8];
            buf.copy_from_slice(&self.source[self.index..self.index + 8]);
            self.bit_container = u64::from_le_bytes(buf);
        } else if self.index > 0 {
            let mut buf = [0_u8; 8];
            let copy_len = self.source.len().min(8);
            buf[..copy_len].copy_from_slice(&self.source[..copy_len]);
            self.bit_container = u64::from_le_bytes(buf);
            self.bits_consumed -= 8 * (self.index as u8);
            self.index = 0;
            self.bit_container <<= self.bits_consumed;
            self.extra_bits += usize::from(self.bits_consumed);
            self.bits_consumed = 0;
        } else {
            if self.bits_consumed < 64 {
                self.bit_container <<= self.bits_consumed;
            } else {
                self.bit_container = 0;
            }
            self.extra_bits += usize::from(self.bits_consumed);
            self.bits_consumed = 0;
        }
    }

    pub(super) fn get_bits(&mut self, n: u8) -> u64 {
        if n == 0 {
            return 0;
        }
        if self.bits_consumed + n > 64 {
            self.refill();
        }
        let mask = if n == 64 { u64::MAX } else { (1_u64 << n) - 1 };
        let value = (self.bit_container >> (64 - self.bits_consumed - n)) & mask;
        self.bits_consumed += n;
        value
    }

    pub(super) fn skip_sentinel(&mut self) -> DesignResult<()> {
        for _ in 0..8 {
            if self.get_bits(1) == 1 {
                return Ok(());
            }
        }
        Err(codec_err(
            "invalid Zstd reversed bitstream sentinel padding",
        ))
    }
}

pub(super) struct PreflightHuffTable {
    num_bits: [u8; HUFF_TABLE_LEN],
    pub(super) max_num_bits: u8,
}

impl PreflightHuffTable {
    pub(super) fn new() -> Self {
        Self {
            num_bits: [0; HUFF_TABLE_LEN],
            max_num_bits: 0,
        }
    }

    pub(super) fn preflight_literals_section(
        &mut self,
        block: &[u8],
        max_block: usize,
    ) -> DesignResult<(u32, usize)> {
        let (ls_type, regen, hdr_len, body_len, num_streams) = parse_literals_header(block)?;
        if regen as usize > max_block {
            return Err(codec_err(
                "Zstd literals regenerated_size exceeds max block size",
            ));
        }
        let lit_end = hdr_len
            .checked_add(body_len)
            .ok_or_else(|| codec_err("Zstd literals overflow"))?;
        if lit_end > block.len() {
            return Err(codec_err("truncated Zstd literals section"));
        }
        let body = &block[hdr_len..lit_end];
        if ls_type == 2 {
            let mut weights = [0_u8; MAX_EXPLICIT_WEIGHTS];
            let (num_weights, tree_bytes) = read_huff_weights(body, &mut weights)?;
            self.build_from_weights(&weights[..num_weights])?;
            self.verify_streams(&body[tree_bytes..], regen, num_streams)?;
        } else if ls_type == 3 {
            if self.max_num_bits == 0 {
                return Err(codec_err(
                    "Zstd Treeless literals without prior Huffman table",
                ));
            }
            self.verify_streams(body, regen, num_streams)?;
        }
        Ok((regen, lit_end))
    }

    fn build_from_weights(&mut self, weights: &[u8]) -> DesignResult<()> {
        let mut weight_sum = 0_u32;
        for &w in weights {
            if w > MAX_HUFF_BITS {
                return Err(DesignError::Codec(format!(
                    "Zstd Huffman weight {w} exceeds max"
                )));
            }
            if w > 0 {
                weight_sum += 1_u32 << (w - 1);
            }
        }
        if weight_sum == 0 {
            return Err(codec_err("Zstd Huffman tree has no weights"));
        }
        let max_bits = highest_bit_set(weight_sum) as u8;
        if max_bits > MAX_HUFF_BITS {
            return Err(DesignError::Codec(format!(
                "Zstd Huffman max bits {max_bits} exceeds max"
            )));
        }
        let table_len = 1_usize << max_bits;
        let left_over = (table_len as u32) - weight_sum;
        if !left_over.is_power_of_two() {
            return Err(codec_err(
                "Zstd Huffman weight sum leftover is not a power of two",
            ));
        }
        let mut bit_ranks = [0_u32; (MAX_HUFF_BITS as usize) + 1];
        for &w in weights {
            bit_ranks[usize::from(if w > 0 { max_bits + 1 - w } else { 0 })] += 1;
        }
        bit_ranks[usize::from(max_bits + 1 - highest_bit_set(left_over) as u8)] += 1;
        let mut cursor = 0_usize;
        for nb in (1..=max_bits).rev() {
            let span = (bit_ranks[usize::from(nb)] as usize) << (max_bits - nb);
            if cursor + span > table_len {
                return Err(codec_err("Zstd Huffman table rank overflow"));
            }
            self.num_bits[cursor..cursor + span].fill(nb);
            cursor += span;
        }
        if cursor != table_len {
            return Err(codec_err("Zstd Huffman table rank total mismatch"));
        }
        self.max_num_bits = max_bits;
        Ok(())
    }

    fn verify_streams(&self, source: &[u8], regen: u32, num_streams: u8) -> DesignResult<()> {
        let emitted = if num_streams == 4 {
            if source.len() < 6 {
                return Err(codec_err("truncated Zstd 4-stream Huffman jump table"));
            }
            let j1 = usize::from(u16::from_le_bytes([source[0], source[1]]));
            let j2 = j1
                .checked_add(usize::from(u16::from_le_bytes([source[2], source[3]])))
                .ok_or_else(|| codec_err("Zstd Huffman jump table overflow"))?;
            let j3 = j2
                .checked_add(usize::from(u16::from_le_bytes([source[4], source[5]])))
                .ok_or_else(|| codec_err("Zstd Huffman jump table overflow"))?;
            let data = &source[6..];
            if data.len() < j3 {
                return Err(codec_err(
                    "Zstd Huffman jump table extends past literals section",
                ));
            }
            let mut total = 0_u32;
            for stream in [&data[..j1], &data[j1..j2], &data[j2..j3], &data[j3..]] {
                total += self.count_stream(stream, regen.saturating_sub(total), true)?;
            }
            total
        } else {
            self.count_stream(source, regen, false)?
        };
        if emitted != regen {
            return Err(DesignError::Codec(format!(
                "Zstd Huffman literal count mismatch: emitted {emitted} != declared {regen}"
            )));
        }
        Ok(())
    }

    fn count_stream(&self, stream: &[u8], max_symbols: u32, strict_end: bool) -> DesignResult<u32> {
        let mut br = BitReaderReversed::new(stream);
        br.skip_sentinel()?;
        let max_bits = self.max_num_bits;
        let mask = (1_u64 << max_bits) - 1;
        let end_limit = -isize::from(max_bits);
        let mut state = br.get_bits(max_bits) & mask;
        let mut emitted = 0_u32;
        while br.bits_remaining() > end_limit {
            emitted += 1;
            if emitted > max_symbols {
                return Err(codec_err(
                    "Zstd Huffman literals exceed declared regenerated_size",
                ));
            }
            let nb = self.num_bits[state as usize];
            if nb == 0 {
                return Err(codec_err("invalid zero-length Zstd Huffman prefix code"));
            }
            state = ((state << nb) & mask) | br.get_bits(nb);
        }
        if strict_end && br.bits_remaining() != end_limit {
            return Err(codec_err(
                "Zstd Huffman 4-stream bitstream alignment mismatch",
            ));
        }
        Ok(emitted)
    }
}

fn parse_literals_header(raw: &[u8]) -> DesignResult<(u8, u32, usize, usize, u8)> {
    let &b0 = raw
        .first()
        .ok_or_else(|| codec_err("empty Zstd compressed block"))?;
    let (ls_type, sf) = (b0 & 0x3, (b0 >> 2) & 0x3);
    if ls_type <= 1 {
        let (hdr_len, regen) = match sf {
            0 | 2 => (1, u32::from(b0 >> 3)),
            1 if raw.len() >= 2 => (2, u32::from(b0 >> 4) + (u32::from(raw[1]) << 4)),
            3 if raw.len() >= 3 => (
                3,
                u32::from(b0 >> 4) + (u32::from(raw[1]) << 4) + (u32::from(raw[2]) << 12),
            ),
            _ => return Err(codec_err("truncated Zstd literals header")),
        };
        return Ok((
            ls_type,
            regen,
            hdr_len,
            if ls_type == 0 { regen as usize } else { 1 },
            0,
        ));
    }
    let streams = if sf == 0 { 1 } else { 4 };
    let (hdr_len, regen, comp) = match sf {
        0 | 1 if raw.len() >= 3 => (
            3,
            u32::from(b0 >> 4) + ((u32::from(raw[1]) & 0x3f) << 4),
            u32::from(raw[1] >> 6) + (u32::from(raw[2]) << 2),
        ),
        2 if raw.len() >= 4 => (
            4,
            u32::from(b0 >> 4) + (u32::from(raw[1]) << 4) + ((u32::from(raw[2]) & 0x3) << 12),
            u32::from(raw[2] >> 2) + (u32::from(raw[3]) << 6),
        ),
        3 if raw.len() >= 5 => (
            5,
            u32::from(b0 >> 4) + (u32::from(raw[1]) << 4) + ((u32::from(raw[2]) & 0x3f) << 12),
            u32::from(raw[2] >> 6) + (u32::from(raw[3]) << 2) + (u32::from(raw[4]) << 10),
        ),
        _ => return Err(codec_err("truncated Zstd literals header")),
    };
    Ok((ls_type, regen, hdr_len, comp as usize, streams))
}

fn read_huff_weights(
    source: &[u8],
    weights: &mut [u8; MAX_EXPLICIT_WEIGHTS],
) -> DesignResult<(usize, usize)> {
    let &header = source
        .first()
        .ok_or_else(|| codec_err("empty Zstd Huffman tree header"))?;
    let rest = &source[1..];
    if header < 128 {
        let payload_len = usize::from(header);
        if payload_len > rest.len() {
            return Err(codec_err("truncated FSE-compressed Zstd Huffman weights"));
        }
        let mut fse = PreflightFseTable::<64>::new();
        let fse_hdr_len = fse.build_from_slice(&rest[..payload_len], 6, 255)?;
        if fse_hdr_len > payload_len {
            return Err(codec_err(
                "Zstd Huffman FSE header exceeds weight block length",
            ));
        }
        let mut br = BitReaderReversed::new(&rest[fse_hdr_len..payload_len]);
        br.skip_sentinel()?;
        let (mut dec1, mut dec2, mut count) =
            (fse.init_state(&mut br)?, fse.init_state(&mut br)?, 0_usize);
        loop {
            push_weight(weights, &mut count, dec1.symbol)?;
            dec1 = fse.update_state(dec1, &mut br)?;
            if br.bits_remaining() <= -1 {
                push_weight(weights, &mut count, dec2.symbol)?;
                break;
            }
            push_weight(weights, &mut count, dec2.symbol)?;
            dec2 = fse.update_state(dec2, &mut br)?;
            if br.bits_remaining() <= -1 {
                push_weight(weights, &mut count, dec1.symbol)?;
                break;
            }
        }
        Ok((count, 1 + payload_len))
    } else {
        let num_weights = usize::from(header - 127);
        let bytes_needed = num_weights.div_ceil(2);
        if rest.len() < bytes_needed {
            return Err(codec_err("truncated direct Zstd Huffman weights"));
        }
        for (idx, slot) in weights[..num_weights].iter_mut().enumerate() {
            *slot = if idx.is_multiple_of(2) {
                rest[idx / 2] >> 4
            } else {
                rest[idx / 2] & 0x0f
            };
        }
        Ok((num_weights, 1 + bytes_needed))
    }
}

fn push_weight(
    weights: &mut [u8; MAX_EXPLICIT_WEIGHTS],
    count: &mut usize,
    w: u8,
) -> DesignResult<()> {
    if *count >= MAX_EXPLICIT_WEIGHTS {
        return Err(codec_err("too many Zstd Huffman weights"));
    }
    weights[*count] = w;
    *count += 1;
    Ok(())
}
