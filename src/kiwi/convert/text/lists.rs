//! `textData.lines`: what each line of a text is in a list.

use crate::ir::{LineList, ListCounter, ListStyle, canonical_list};
use crate::kiwi::schema_table::KiwiValue;

pub(in crate::kiwi::convert) const LINE_IGNORED: &str = "TextLineStyleIgnored";
pub(in crate::kiwi::convert) const LINE_IGNORED_MESSAGE: &str = "a line of this text is a quote, a header or a checklist, runs in a stated direction, has a style of its own, or its list does not start with the first number; the original data is kept for export, but the language has no word for it";

const LINE_TYPES: [&str; 3] = ["PLAIN", "ORDERED_LIST", "UNORDERED_LIST"];

fn lines(text_data: &KiwiValue) -> &[KiwiValue] {
    let lines = text_data.field("lines").and_then(KiwiValue::as_array);
    lines.unwrap_or_default()
}

/// The list of each line of `text_data` in its shortest form.
pub(in crate::kiwi::convert) fn list_from_wire(text_data: &KiwiValue) -> Vec<LineList> {
    let list = lines(text_data).iter().map(|line| {
        let style = match line.field("lineType").and_then(KiwiValue::as_str) {
            Some("ORDERED_LIST") => ListStyle::Ordered,
            Some("UNORDERED_LIST") => ListStyle::Unordered,
            _ => ListStyle::None,
        };
        let level = line.field("indentationLevel").and_then(KiwiValue::as_i32);
        let level = level.and_then(|level| u8::try_from(level).ok());
        let least = LineList::new(style);
        LineList {
            style,
            level: level.unwrap_or_default().max(least.level),
        }
    });
    canonical_list(list.collect())
}

/// Whether a line says something that [`list_from_wire`] leaves out.
pub(in crate::kiwi::convert) fn says_more(text_data: &KiwiValue) -> bool {
    let is_set = |line: &KiwiValue, field| {
        let value = line.field(field).and_then(KiwiValue::as_i32);
        value.is_some_and(|value| value != 0)
    };
    let is_other = |line: &KiwiValue, field, known: &[&str]| {
        let word = line.field(field).and_then(KiwiValue::as_str);
        word.is_some_and(|word| !known.contains(&word))
    };
    let mut lines = lines(text_data).iter();
    lines.any(|line| {
        is_set(line, "styleId")
            || is_set(line, "listStartOffset")
            || is_other(line, "lineType", &LINE_TYPES)
            || is_other(line, "sourceDirectionality", &["AUTO"])
    })
}

/// The lines of `stored` where they say `content` and `list`, with all that has no word; else as [`list_to_wire`].
pub(in crate::kiwi::convert) fn lines_over(
    stored: Option<&KiwiValue>,
    content: &str,
    list: &[LineList],
) -> KiwiValue {
    let same = stored.filter(|stored| {
        let characters = stored.field("characters").and_then(KiwiValue::as_str);
        characters == Some(content) && says_more(stored) && list_from_wire(stored) == list
    });
    let lines = same.and_then(|stored| stored.field("lines"));
    lines
        .cloned()
        .unwrap_or_else(|| list_to_wire(content, list))
}

/// What Figma stores for each line of `content`.
pub(in crate::kiwi::convert) fn list_to_wire(content: &str, list: &[LineList]) -> KiwiValue {
    let mut counter = ListCounter::default();
    let line = |at: usize| {
        let line = list.get(at).or(list.last()).copied().unwrap_or_default();
        let line_type = match line.style {
            ListStyle::Ordered => "ORDERED_LIST",
            ListStyle::Unordered => "UNORDERED_LIST",
            ListStyle::None => "PLAIN",
        };
        let is_first = counter.next(line) == Some(1);
        let fields = [
            ("lineType", KiwiValue::enum_named(line_type)),
            ("styleId", KiwiValue::Int(0)),
            ("indentationLevel", KiwiValue::Int(i32::from(line.level))),
            ("sourceDirectionality", KiwiValue::enum_named("AUTO")),
            ("listStartOffset", KiwiValue::Int(0)),
            ("isFirstLineOfList", KiwiValue::Bool(is_first)),
        ];
        KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
    };
    KiwiValue::Array((0..content.split('\n').count()).map(line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_lines_round_trip() {
        let item = |style, level| LineList { style, level };
        let list = vec![
            LineList::default(),
            item(ListStyle::Unordered, 1),
            item(ListStyle::Ordered, 2),
            item(ListStyle::Unordered, 1),
        ];
        let lines = list_to_wire("a\nb\nc\nd\ne", &list);
        let first: Vec<_> = lines.as_array().expect("lines").iter().collect();
        let first = first.iter().map(|line| line.field("isFirstLineOfList"));
        let first: Vec<_> = first
            .map(|flag| flag.and_then(KiwiValue::as_bool))
            .collect();
        let [yes, no] = [Some(true), Some(false)];
        assert_eq!(first, [no, yes, yes, no, no]);
        let text = KiwiValue::Object([("lines".to_owned(), lines)].into());
        assert_eq!(list_from_wire(&text), list);
        assert!(!says_more(&text));
    }
}
