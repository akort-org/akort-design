mod huff;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::ZSTD_MAGIC;
use crate::kiwi::wire::compress::ZSTD_MAX_BLOCK_SIZE;

use huff::{BitReaderReversed, PreflightHuffTable};

const LL_DEFAULT_PROBS: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
const OF_DEFAULT_PROBS: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];
const ML_DEFAULT_PROBS: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
const LL_EXTRA_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];
const LL_BASELINES: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
const ML_EXTRA_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];
const ML_BASELINES: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZstdFrameHeader {
    pub window_bytes: usize,
    pub content_size: Option<u64>,
    pub header_len: usize,
    pub has_checksum: bool,
    pub has_dict_id: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZstdFrameBlockSummary {
    pub window_bytes: usize,
    pub exact_decoded_bytes: usize,
    pub frame_bytes: usize,
    pub block_count: usize,
}

pub(super) fn codec_err(msg: &str) -> DesignError {
    DesignError::Codec(msg.to_owned())
}
fn limit_err(limit: &'static str, actual: u64, max: usize) -> DesignError {
    DesignError::LimitExceeded {
        limit,
        actual,
        max: max as u64,
    }
}

pub fn parse_zstd_frame_header(
    input: &[u8],
    max_window: usize,
    max_output: usize,
) -> DesignResult<ZstdFrameHeader> {
    if input.len() < 5 {
        return Err(codec_err("truncated Zstd frame header"));
    }
    let magic = u32::from_le_bytes([input[0], input[1], input[2], input[3]]);
    if magic != u32::from_le_bytes(ZSTD_MAGIC) {
        return Err(DesignError::Codec(format!(
            "invalid Zstd magic: 0x{magic:08x}"
        )));
    }
    let fhd = input[4];
    let (fcs_flag, single_segment, has_checksum) =
        (fhd >> 6, ((fhd >> 5) & 1) != 0, ((fhd >> 2) & 1) != 0);
    if ((fhd >> 3) & 1) != 0 {
        return Err(codec_err("invalid Zstd frame header: reserved bit set"));
    }
    let (mut pos, mut window_bytes) = (5_usize, 0_usize);
    if !single_segment {
        let &wd = input
            .get(pos)
            .ok_or_else(|| codec_err("truncated Zstd window descriptor"))?;
        pos += 1;
        let window_log = 10 + u64::from(wd >> 3);
        if window_log >= 63 {
            return Err(limit_err("MAX_ZSTD_WINDOW_BYTES", u64::MAX, max_window));
        }
        let base = 1_u64 << window_log;
        let window_size = base.saturating_add((base / 8).saturating_mul(u64::from(wd & 0x7)));
        if window_size > max_window as u64 {
            return Err(limit_err("MAX_ZSTD_WINDOW_BYTES", window_size, max_window));
        }
        window_bytes = window_size as usize;
    }
    let dict_len = match fhd & 0x3 {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    let dict_end = pos
        .checked_add(dict_len)
        .ok_or_else(|| codec_err("Zstd header overflow"))?;
    if dict_end > input.len() {
        return Err(codec_err("truncated Zstd dictionary ID in frame header"));
    }
    let has_dict_id = input[pos..dict_end].iter().any(|&b| b != 0);
    pos = dict_end;
    let fcs_len = match fcs_flag {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let mut content_size = None;
    if fcs_len > 0 {
        let end = pos
            .checked_add(fcs_len)
            .ok_or_else(|| codec_err("Zstd FCS length overflow"))?;
        if end > input.len() {
            return Err(codec_err("truncated Zstd frame content size"));
        }
        let mut fcs = 0_u64;
        for (i, &b) in input[pos..end].iter().enumerate() {
            fcs |= u64::from(b) << (i * 8);
        }
        if fcs_len == 2 {
            fcs = fcs.saturating_add(256);
        }
        if fcs > max_output as u64 {
            return Err(limit_err("MAX_KIWI_DECOMPRESSED_BYTES", fcs, max_output));
        }
        if single_segment {
            if fcs > max_window as u64 {
                return Err(limit_err("MAX_ZSTD_WINDOW_BYTES", fcs, max_window));
            }
            window_bytes = fcs as usize;
        }
        content_size = Some(fcs);
        pos = end;
    }
    Ok(ZstdFrameHeader {
        window_bytes,
        content_size,
        header_len: pos,
        has_checksum,
        has_dict_id,
    })
}

pub fn preflight_zstd_frame_blocks(
    input: &[u8],
    max_window: usize,
    max_output: usize,
) -> DesignResult<ZstdFrameBlockSummary> {
    let header = parse_zstd_frame_header(input, max_window, max_output)?;
    if header.has_dict_id {
        return Err(codec_err("Zstd dictionary frames are unsupported"));
    }
    let max_block = ZSTD_MAX_BLOCK_SIZE.min(header.window_bytes.max(1));
    let (mut pos, mut total_decoded, mut block_count) = (header.header_len, 0_usize, 0_usize);
    let mut state = PreflightState::new();
    loop {
        if pos + 3 > input.len() {
            return Err(codec_err("truncated Zstd block header"));
        }
        let (h0, h1, h2) = (input[pos], input[pos + 1], input[pos + 2]);
        pos += 3;
        let (last_block, block_type) = ((h0 & 1) != 0, (h0 >> 1) & 0x3);
        let block_size = usize::from(h0 >> 3) | (usize::from(h1) << 5) | (usize::from(h2) << 13);
        if block_type == 3 {
            return Err(codec_err("reserved Zstd block type"));
        }
        if block_size > max_block {
            return Err(codec_err("Zstd block size exceeds max block size"));
        }
        let block_decoded = match block_type {
            0 => {
                let end = pos
                    .checked_add(block_size)
                    .ok_or_else(|| codec_err("Zstd raw block overflow"))?;
                if end > input.len() {
                    return Err(codec_err("truncated Zstd raw block"));
                }
                pos = end;
                block_size
            }
            1 => {
                if pos + 1 > input.len() {
                    return Err(codec_err("truncated Zstd RLE block"));
                }
                pos += 1;
                block_size
            }
            _ => {
                let end = pos
                    .checked_add(block_size)
                    .ok_or_else(|| codec_err("Zstd block overflow"))?;
                if end > input.len() {
                    return Err(codec_err("truncated Zstd compressed block"));
                }
                let decoded = preflight_compressed_block(&input[pos..end], max_block, &mut state)?;
                pos = end;
                decoded
            }
        };
        total_decoded = total_decoded
            .checked_add(block_decoded)
            .ok_or_else(|| limit_err("MAX_KIWI_DECOMPRESSED_BYTES", u64::MAX, max_output))?;
        if total_decoded > max_output {
            return Err(limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                total_decoded as u64,
                max_output,
            ));
        }
        block_count += 1;
        if last_block {
            if header.has_checksum {
                let end = pos
                    .checked_add(4)
                    .ok_or_else(|| codec_err("Zstd checksum overflow"))?;
                if end > input.len() {
                    return Err(codec_err("truncated Zstd content checksum"));
                }
                pos = end;
            }
            if let Some(fcs) = header.content_size
                && total_decoded as u64 != fcs
            {
                return Err(DesignError::Codec(format!(
                    "Zstd decoded size {total_decoded} != frame content size {fcs}"
                )));
            }
            return Ok(ZstdFrameBlockSummary {
                window_bytes: header.window_bytes,
                exact_decoded_bytes: total_decoded,
                frame_bytes: pos,
                block_count,
            });
        }
    }
}

struct PreflightState {
    huff: PreflightHuffTable,
    ll: SeqTableSlot<512>,
    of: SeqTableSlot<256>,
    ml: SeqTableSlot<512>,
}

impl PreflightState {
    fn new() -> Self {
        Self {
            huff: PreflightHuffTable::new(),
            ll: SeqTableSlot::new(),
            of: SeqTableSlot::new(),
            ml: SeqTableSlot::new(),
        }
    }
}

struct SeqTableSlot<const N: usize> {
    table: PreflightFseTable<N>,
    rle: Option<u8>,
    initialized: bool,
}

impl<const N: usize> SeqTableSlot<N> {
    fn new() -> Self {
        Self {
            table: PreflightFseTable::new(),
            rle: None,
            initialized: false,
        }
    }

    fn update(
        &mut self,
        mode: u8,
        src: &[u8],
        max_log: u8,
        max_sym: u8,
        def_log: u8,
        def_probs: &[i32],
    ) -> DesignResult<usize> {
        match mode {
            0 => {
                self.table
                    .build_from_probabilities(def_log, def_probs, max_sym)?;
                self.rle = None;
                self.initialized = true;
                Ok(0)
            }
            1 => {
                let &sym = src
                    .first()
                    .ok_or_else(|| codec_err("missing Zstd RLE sequence symbol"))?;
                if sym > max_sym {
                    return Err(codec_err("Zstd RLE sequence symbol out of range"));
                }
                self.rle = Some(sym);
                self.initialized = true;
                Ok(1)
            }
            2 => {
                let used = self.table.build_from_slice(src, max_log, max_sym)?;
                self.rle = None;
                self.initialized = true;
                Ok(used)
            }
            _ if self.initialized => Ok(0),
            _ => Err(codec_err("Zstd Repeat sequence mode without prior table")),
        }
    }
}

fn preflight_compressed_block(
    block: &[u8],
    max_block: usize,
    state: &mut PreflightState,
) -> DesignResult<usize> {
    let (regen, lit_end) = state.huff.preflight_literals_section(block, max_block)?;
    let seq_slice = &block[lit_end..];
    let (num_sequences, modes, seq_hdr_len) = parse_sequences_header(seq_slice)?;
    if num_sequences as usize > max_block / 3 {
        return Err(codec_err("Zstd sequence count exceeds max block capacity"));
    }
    let seq_body = &seq_slice[seq_hdr_len..];
    if num_sequences == 0 {
        if !seq_body.is_empty() {
            return Err(codec_err(
                "unexpected trailing bytes in zero-sequence Zstd block",
            ));
        }
        return Ok(regen as usize);
    }
    let modes = modes.ok_or_else(|| codec_err("missing Zstd sequence modes"))?;
    let mut off = state
        .ll
        .update(modes >> 6, seq_body, 9, 35, 6, &LL_DEFAULT_PROBS)?;
    off += state.of.update(
        (modes >> 4) & 0x3,
        &seq_body[off..],
        8,
        31,
        5,
        &OF_DEFAULT_PROBS,
    )?;
    off += state.ml.update(
        (modes >> 2) & 0x3,
        &seq_body[off..],
        9,
        52,
        6,
        &ML_DEFAULT_PROBS,
    )?;
    let mut br = BitReaderReversed::new(&seq_body[off..]);
    br.skip_sentinel()?;
    let mut ll_st = if state.ll.rle.is_none() {
        Some(state.ll.table.init_state(&mut br)?)
    } else {
        None
    };
    let mut of_st = if state.of.rle.is_none() {
        Some(state.of.table.init_state(&mut br)?)
    } else {
        None
    };
    let mut ml_st = if state.ml.rle.is_none() {
        Some(state.ml.table.init_state(&mut br)?)
    } else {
        None
    };
    let (mut total_ll, mut total_ml) = (0_u64, 0_u64);
    for seq_idx in 0..num_sequences {
        let ll_code = state
            .ll
            .rle
            .or_else(|| ll_st.map(|s| s.symbol))
            .ok_or_else(|| codec_err("missing LL state"))?;
        let ml_code = state
            .ml
            .rle
            .or_else(|| ml_st.map(|s| s.symbol))
            .ok_or_else(|| codec_err("missing ML state"))?;
        let of_code = state
            .of
            .rle
            .or_else(|| of_st.map(|s| s.symbol))
            .ok_or_else(|| codec_err("missing OF state"))?;
        if ll_code > 35 || ml_code > 52 || of_code > 31 {
            return Err(codec_err("Zstd sequence code out of range"));
        }
        let _obits = br.get_bits(of_code);
        let ml_add = br.get_bits(ML_EXTRA_BITS[usize::from(ml_code)]);
        let ll_add = br.get_bits(LL_EXTRA_BITS[usize::from(ll_code)]);
        total_ll = total_ll.saturating_add(u64::from(LL_BASELINES[usize::from(ll_code)]) + ll_add);
        total_ml = total_ml.saturating_add(u64::from(ML_BASELINES[usize::from(ml_code)]) + ml_add);
        if total_ll > u64::from(regen) {
            return Err(codec_err(
                "Zstd sequence literal lengths exceed literals section",
            ));
        }
        if u64::from(regen).saturating_add(total_ml) > max_block as u64 {
            return Err(codec_err(
                "Zstd compressed block decoded size exceeds max block size",
            ));
        }
        if seq_idx + 1 < num_sequences {
            if let Some(st) = ll_st {
                ll_st = Some(state.ll.table.update_state(st, &mut br)?);
            }
            if let Some(st) = ml_st {
                ml_st = Some(state.ml.table.update_state(st, &mut br)?);
            }
            if let Some(st) = of_st {
                of_st = Some(state.of.table.update_state(st, &mut br)?);
            }
        }
        if br.bits_remaining() < 0 {
            return Err(codec_err("truncated Zstd sequences bitstream"));
        }
    }
    if br.bits_remaining() != 0 {
        return Err(codec_err("trailing bits in Zstd sequences bitstream"));
    }
    Ok((regen as usize) + (total_ml as usize))
}

fn parse_sequences_header(raw: &[u8]) -> DesignResult<(u32, Option<u8>, usize)> {
    let &b0 = raw
        .first()
        .ok_or_else(|| codec_err("missing Zstd sequences header"))?;
    match b0 {
        0 => Ok((0, None, 1)),
        1..=127 if raw.len() >= 2 => Ok((u32::from(b0), Some(raw[1]), 2)),
        128..=254 if raw.len() >= 2 => {
            let num = ((u32::from(b0) - 128) << 8) + u32::from(raw[1]);
            if num == 0 {
                Ok((0, None, 2))
            } else if raw.len() >= 3 {
                Ok((num, Some(raw[2]), 3))
            } else {
                Err(codec_err("truncated Zstd sequences header"))
            }
        }
        255 if raw.len() >= 4 => Ok((
            u32::from(raw[1]) + (u32::from(raw[2]) << 8) + 0x7f00,
            Some(raw[3]),
            4,
        )),
        _ => Err(codec_err("truncated Zstd sequences header")),
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct FseEntry {
    pub(super) base_line: u16,
    pub(super) num_bits: u8,
    pub(super) symbol: u8,
}

pub(super) struct PreflightFseTable<const N: usize> {
    entries: [FseEntry; N],
    accuracy_log: u8,
}

impl<const N: usize> PreflightFseTable<N> {
    pub(super) fn new() -> Self {
        Self {
            entries: [FseEntry::default(); N],
            accuracy_log: 0,
        }
    }

    fn init_state(&self, br: &mut BitReaderReversed<'_>) -> DesignResult<FseEntry> {
        if self.accuracy_log == 0 {
            return Err(codec_err("uninitialized Zstd FSE table"));
        }
        let idx = br.get_bits(self.accuracy_log) as usize;
        if idx >= (1_usize << self.accuracy_log) {
            return Err(codec_err("Zstd FSE state out of bounds"));
        }
        Ok(self.entries[idx])
    }

    fn update_state(&self, st: FseEntry, br: &mut BitReaderReversed<'_>) -> DesignResult<FseEntry> {
        let idx = usize::from(st.base_line) + (br.get_bits(st.num_bits) as usize);
        if idx >= (1_usize << self.accuracy_log) {
            return Err(codec_err("Zstd FSE transition out of bounds"));
        }
        Ok(self.entries[idx])
    }

    pub(super) fn build_from_slice(
        &mut self,
        src: &[u8],
        max_log: u8,
        max_sym: u8,
    ) -> DesignResult<usize> {
        let mut br = ForwardBitReader::new(src);
        let acc_log = 5 + (br.get_bits(4)? as u8);
        if acc_log > max_log || (1_usize << acc_log) > N {
            return Err(DesignError::Codec(format!(
                "Zstd FSE accuracy log {acc_log} exceeds {max_log}"
            )));
        }
        let (prob_sum, max_len) = (1_u32 << acc_log, usize::from(max_sym) + 1);
        let (mut prob_counter, mut probs, mut count) = (0_u32, [0_i32; 256], 0_usize);
        while prob_counter < prob_sum {
            let max_rem = prob_sum - prob_counter + 1;
            let bits = highest_bit_set(max_rem);
            let raw = br.get_bits(bits as usize)? as u32;
            let (low, mask) = (((1_u32 << bits) - 1) - max_rem, (1_u32 << (bits - 1)) - 1);
            let small = raw & mask;
            let value = if small < low {
                br.return_bits(1);
                small
            } else if raw > mask {
                raw - low
            } else {
                raw
            };
            let prob = (value as i32) - 1;
            if count >= max_len {
                return Err(codec_err("Zstd FSE table has too many symbols"));
            }
            probs[count] = prob;
            count += 1;
            if prob > 0 {
                prob_counter = prob_counter.saturating_add(prob as u32);
            } else if prob == -1 {
                prob_counter = prob_counter.saturating_add(1);
            } else {
                loop {
                    let skip = br.get_bits(2)? as usize;
                    let next = count.saturating_add(skip);
                    if next > max_len {
                        return Err(codec_err("Zstd FSE zero-skip exceeds max symbols"));
                    }
                    probs[count..next].fill(0);
                    count = next;
                    if skip != 3 {
                        break;
                    }
                }
            }
        }
        if prob_counter != prob_sum {
            return Err(codec_err("Zstd FSE probability sum mismatch"));
        }
        self.build_from_probabilities(acc_log, &probs[..count], max_sym)?;
        Ok(br.bytes_read())
    }

    pub(super) fn build_from_probabilities(
        &mut self,
        acc_log: u8,
        probs: &[i32],
        max_sym: u8,
    ) -> DesignResult<()> {
        let table_size = 1_usize << acc_log;
        if acc_log == 0 || table_size > N || probs.len() > usize::from(max_sym) + 1 {
            return Err(codec_err("invalid Zstd FSE table parameters"));
        }
        self.entries[..table_size].fill(FseEntry::default());
        let mut neg_idx = table_size;
        for (sym, &prob) in probs.iter().enumerate() {
            if prob == -1 {
                if neg_idx == 0 {
                    return Err(codec_err("Zstd FSE negative probability overflow"));
                }
                neg_idx -= 1;
                self.entries[neg_idx] = FseEntry {
                    base_line: 0,
                    num_bits: acc_log,
                    symbol: sym as u8,
                };
            }
        }
        let (step, mask, mut pos) = ((table_size >> 1) + (table_size >> 3) + 3, table_size - 1, 0);
        for (sym, &prob) in probs.iter().enumerate() {
            if prob <= 0 {
                continue;
            }
            if neg_idx == 0 {
                return Err(codec_err("Zstd FSE table overflow"));
            }
            for _ in 0..prob {
                self.entries[pos].symbol = sym as u8;
                pos = (pos + step) & mask;
                while pos >= neg_idx {
                    pos = (pos + step) & mask;
                }
            }
        }
        let mut sym_count = [0_u32; 256];
        for entry in &mut self.entries[..neg_idx] {
            let sym = usize::from(entry.symbol);
            let prob = *probs
                .get(sym)
                .ok_or_else(|| codec_err("Zstd FSE symbol index out of range"))?;
            if prob <= 0 {
                return Err(codec_err("Zstd FSE invalid symbol probability"));
            }
            let state_num = sym_count[sym];
            sym_count[sym] += 1;
            let (bl, nb) = calc_fse_baseline_and_bits(table_size as u32, prob as u32, state_num);
            if nb > acc_log {
                return Err(codec_err("Zstd FSE num_bits exceeds accuracy log"));
            }
            entry.base_line = bl as u16;
            entry.num_bits = nb;
        }
        self.accuracy_log = acc_log;
        Ok(())
    }
}

struct ForwardBitReader<'a> {
    source: &'a [u8],
    bit_pos: usize,
}

impl<'a> ForwardBitReader<'a> {
    fn new(source: &'a [u8]) -> Self {
        Self { source, bit_pos: 0 }
    }
    fn bytes_read(&self) -> usize {
        self.bit_pos.div_ceil(8)
    }
    fn return_bits(&mut self, n: usize) {
        self.bit_pos -= n;
    }
    fn get_bits(&mut self, n: usize) -> DesignResult<u64> {
        if n == 0 {
            return Ok(0);
        }
        if n > 64 || self.bit_pos.saturating_add(n) > self.source.len().saturating_mul(8) {
            return Err(codec_err("truncated Zstd FSE header bitstream"));
        }
        let mut val = 0_u64;
        for i in 0..n {
            let bit =
                u64::from((self.source[(self.bit_pos + i) / 8] >> ((self.bit_pos + i) & 7)) & 1);
            val |= bit << i;
        }
        self.bit_pos += n;
        Ok(val)
    }
}

pub(super) fn highest_bit_set(x: u32) -> u32 {
    u32::BITS - x.leading_zeros()
}

fn calc_fse_baseline_and_bits(total: u32, prob: u32, state_num: u32) -> (u32, u8) {
    let hb = highest_bit_set(prob);
    let slices = if (1_u32 << (hb - 1)) == prob {
        prob
    } else {
        1_u32 << hb
    };
    let (double_slices, width) = (slices - prob, total / slices);
    let bits = (highest_bit_set(width) - 1) as u8;
    if state_num < double_slices {
        (
            (prob - double_slices) * width + state_num * width * 2,
            bits + 1,
        )
    } else {
        ((state_num - double_slices) * width, bits)
    }
}
