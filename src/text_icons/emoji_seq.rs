//! Unicode emoji sequence scanning for self-shaped text runs.

use std::ops::Range;

const VARIATION_SELECTOR_TEXT: char = '\u{FE0E}';
const VARIATION_SELECTOR_EMOJI: char = '\u{FE0F}';
const COMBINING_ENCLOSING_KEYCAP: char = '\u{20E3}';
const ZERO_WIDTH_JOINER: char = '\u{200D}';
const BLACK_FLAG: char = '\u{1F3F4}';
const CANCEL_TAG: char = '\u{E007F}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmojiSpan {
    pub(crate) range: Range<usize>,
    pub(crate) code_points: Vec<u32>,
}

/// Finds non-overlapping color emoji sequences in `text` (UTS #51).
pub(crate) fn find_emoji_sequences(text: &str) -> Vec<EmojiSpan> {
    if text.is_ascii() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = match_emoji_at(&chars, i) {
            let start_byte = chars[i].0;
            let end_byte = chars.get(end).map_or(text.len(), |&(b, _)| b);
            let code_points = chars[i..end].iter().map(|&(_, c)| u32::from(c)).collect();
            out.push(EmojiSpan {
                range: start_byte..end_byte,
                code_points,
            });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Returns the index in `spans` containing `byte_offset`, if any.
pub(crate) fn emoji_span_at(spans: &[EmojiSpan], byte_offset: usize) -> Option<usize> {
    if spans.is_empty() {
        return None;
    }
    let idx = spans.partition_point(|span| span.range.end <= byte_offset);
    spans
        .get(idx)
        .filter(|span| span.range.start <= byte_offset && byte_offset < span.range.end)
        .map(|_| idx)
}

/// Fallback code points for a cluster shaped by a color font outside the UTS #51 table.
pub(crate) fn cluster_code_points(text: &str, byte_offset: usize) -> Vec<u32> {
    let Some(tail) = text.get(byte_offset..) else {
        return Vec::new();
    };
    let mut chars = tail.chars();
    let Some(first) = chars.next() else {
        return Vec::new();
    };
    let mut out = vec![u32::from(first)];
    if let Some(next) = chars.next()
        && (next == VARIATION_SELECTOR_EMOJI || is_skin_tone(next))
    {
        out.push(u32::from(next));
    }
    out
}

fn match_emoji_at(chars: &[(usize, char)], start: usize) -> Option<usize> {
    let ch = chars[start].1;
    // Keycap sequence: [0-9#*] U+FE0F? U+20E3
    if is_keycap_base(ch) {
        let mut idx = start + 1;
        if chars
            .get(idx)
            .is_some_and(|&(_, c)| c == VARIATION_SELECTOR_EMOJI)
        {
            idx += 1;
        }
        if chars
            .get(idx)
            .is_some_and(|&(_, c)| c == COMBINING_ENCLOSING_KEYCAP)
        {
            return Some(idx + 1);
        }
        return None;
    }
    // Regional indicator flag pair.
    if is_regional_indicator(ch)
        && chars
            .get(start + 1)
            .is_some_and(|&(_, next)| is_regional_indicator(next))
    {
        return Some(start + 2);
    }
    // Subdivision tag sequence: U+1F3F4 [U+E0020..=U+E007E]+ U+E007F
    if ch == BLACK_FLAG {
        let mut idx = start + 1;
        while chars.get(idx).is_some_and(|&(_, c)| is_tag_spec(c)) {
            idx += 1;
        }
        if idx > start + 1 && chars.get(idx).is_some_and(|&(_, c)| c == CANCEL_TAG) {
            return Some(idx + 1);
        }
    }
    let mut end = match_emoji_component(chars, start, false)?;
    // Extend ZWJ chains.
    while chars.get(end).is_some_and(|&(_, c)| c == ZERO_WIDTH_JOINER)
        && let Some(next_end) = match_emoji_component(chars, end + 1, true)
    {
        end = next_end;
    }
    Some(end)
}

fn match_emoji_component(chars: &[(usize, char)], start: usize, in_zwj: bool) -> Option<usize> {
    let ch = chars.get(start)?.1;
    let next = chars.get(start + 1).map(|&(_, c)| c);
    if next == Some(VARIATION_SELECTOR_TEXT) {
        return None;
    }
    let is_emoji = if is_emoji_presentation_default(ch) {
        true
    } else if is_text_default_emoji(ch) {
        in_zwj
            || next == Some(VARIATION_SELECTOR_EMOJI)
            || next.is_some_and(is_skin_tone)
            || next == Some(ZERO_WIDTH_JOINER)
    } else {
        false
    };
    if !is_emoji {
        return None;
    }
    let mut idx = start + 1;
    if chars
        .get(idx)
        .is_some_and(|&(_, c)| c == VARIATION_SELECTOR_EMOJI)
    {
        idx += 1;
    }
    if chars.get(idx).is_some_and(|&(_, c)| is_skin_tone(c)) {
        idx += 1;
    }
    Some(idx)
}

fn is_keycap_base(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '#' | '*')
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_skin_tone(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_tag_spec(c: char) -> bool {
    ('\u{E0020}'..='\u{E007E}').contains(&c)
}

fn is_emoji_presentation_default(c: char) -> bool {
    matches!(
        c as u32,
        0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF
            | 0x1F201
            | 0x1F21A
            | 0x1F22F
            | 0x1F232..=0x1F236
            | 0x1F238..=0x1F23A
            | 0x1F250..=0x1F251
            | 0x1F300..=0x1F320
            | 0x1F32D..=0x1F335
            | 0x1F337..=0x1F37C
            | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA
            | 0x1F3CF..=0x1F3D3
            | 0x1F3E0..=0x1F3F0
            | 0x1F3F4
            | 0x1F3F8..=0x1F43E
            | 0x1F440
            | 0x1F442..=0x1F4FC
            | 0x1F4FF..=0x1F53D
            | 0x1F54B..=0x1F54E
            | 0x1F550..=0x1F567
            | 0x1F57A
            | 0x1F595..=0x1F596
            | 0x1F5A4
            | 0x1F5FB..=0x1F64F
            | 0x1F680..=0x1F6C5
            | 0x1F6CC
            | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7
            | 0x1F6DC..=0x1F6DF
            | 0x1F6EB..=0x1F6EC
            | 0x1F6F4..=0x1F6FC
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F90C..=0x1F93A
            | 0x1F93C..=0x1F945
            | 0x1F947..=0x1F9FF
            | 0x1FA70..=0x1FA7C
            | 0x1FA80..=0x1FA89
            | 0x1FA8F..=0x1FAC6
            | 0x1FACE..=0x1FADC
            | 0x1FADF..=0x1FAE9
            | 0x1FAF0..=0x1FAF8
    )
}

fn is_text_default_emoji(c: char) -> bool {
    matches!(
        c as u32,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x2328
            | 0x23CF
            | 0x23ED..=0x23EF
            | 0x23F1..=0x23F2
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FC
            | 0x2600..=0x2604
            | 0x260E
            | 0x2611
            | 0x2618
            | 0x261D
            | 0x2620
            | 0x2622..=0x2623
            | 0x2626
            | 0x262A
            | 0x262E..=0x262F
            | 0x2638..=0x263A
            | 0x2640
            | 0x2642
            | 0x265F..=0x2660
            | 0x2663
            | 0x2665..=0x2666
            | 0x2668
            | 0x267B
            | 0x267E
            | 0x2692
            | 0x2694..=0x2697
            | 0x2699
            | 0x269B..=0x269C
            | 0x26A0
            | 0x26A7
            | 0x26B0..=0x26B1
            | 0x26C8
            | 0x26CF
            | 0x26D1
            | 0x26D3
            | 0x26E9
            | 0x26F0..=0x26F1
            | 0x26F4
            | 0x26F7..=0x26F9
            | 0x2702
            | 0x2708..=0x2709
            | 0x270C..=0x270D
            | 0x270F
            | 0x2712
            | 0x2714
            | 0x2716
            | 0x271D
            | 0x2721
            | 0x2733..=0x2734
            | 0x2744
            | 0x2747
            | 0x2763..=0x2764
            | 0x27A1
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1FAFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_emoji_sequences_and_respects_variation_selectors() {
        assert!(find_emoji_sequences("Hello 123!").is_empty());
        // Plain text-default symbols without VS16 stay ordinary text.
        assert!(find_emoji_sequences("\u{25B6} Play \u{00A9} 2026").is_empty());
        // VS15 forces text presentation even on default-emoji code points.
        assert!(find_emoji_sequences("\u{1F680}\u{FE0E}").is_empty());

        let s = "A \u{1F680} \u{25B6}\u{FE0F} \u{1F44D}\u{1F3FD} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F1FA}\u{1F1F8} 1\u{FE0F}\u{20E3}";
        let spans = find_emoji_sequences(s);
        let slices: Vec<&str> = spans.iter().map(|sp| &s[sp.range.clone()]).collect();
        assert_eq!(
            slices,
            [
                "\u{1F680}",
                "\u{25B6}\u{FE0F}",
                "\u{1F44D}\u{1F3FD}",
                "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
                "\u{1F1FA}\u{1F1F8}",
                "1\u{FE0F}\u{20E3}",
            ]
        );
        assert_eq!(emoji_span_at(&spans, 0), None);
        assert_eq!(emoji_span_at(&spans, spans[0].range.start), Some(0));
        assert_eq!(emoji_span_at(&spans, spans[3].range.start + 4), Some(3));
    }
}
