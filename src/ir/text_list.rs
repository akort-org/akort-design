//! The list that each line of a text belongs to. A line ends at `\n`; U+2028 goes on in the same line.

use serde::{Deserialize, Serialize};

use crate::ir::text::TextData;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ListStyle {
    #[default]
    None,
    Ordered,
    Unordered,
}

/// What one line of a text is in a list; the level of the outermost items is 1, that of a plain line 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct LineList {
    pub style: ListStyle,
    pub level: u8,
}

impl LineList {
    /// A line on the level that `style` has when none is stated.
    pub fn new(style: ListStyle) -> Self {
        let level = u8::from(style != ListStyle::None);
        Self { style, level }
    }
}

/// The shortest form of `lines`, whose last entry holds for all lines behind it; empty for a plain text.
pub fn canonical_list(mut lines: Vec<LineList>) -> Vec<LineList> {
    while let [.., before, last] = lines[..]
        && before == last
    {
        lines.pop();
    }
    if lines == [LineList::default()] {
        lines.clear();
    }
    lines
}

impl TextData {
    /// The list of line `at`.
    pub fn list_of_line(&self, at: usize) -> LineList {
        let line = self.list.get(at).or(self.list.last());
        line.copied().unwrap_or_default()
    }

    pub fn has_list(&self) -> bool {
        self.list.iter().any(|line| line.style != ListStyle::None)
    }
}

/// Counts the items of a text from its first line on.
///
/// Each level counts for itself. It goes on behind deeper items, and starts again behind a plain line, an outer item and
/// where bullets turn into numbers. This gives the first lines of lists that Figma stores in carbon and sds.
#[derive(Debug, Default)]
pub struct ListCounter {
    levels: Vec<(ListStyle, usize)>,
}

impl ListCounter {
    /// The number of the item on the next line, from 1; `None` for a plain line.
    pub fn next(&mut self, line: LineList) -> Option<usize> {
        if line.style == ListStyle::None {
            self.levels.clear();
            return None;
        }
        self.levels
            .resize(usize::from(line.level.max(1)), (ListStyle::None, 0));
        let (style, count) = self.levels.last_mut()?;
        *count = if *style == line.style { *count + 1 } else { 1 };
        *style = line.style;
        Some(*count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(style: ListStyle, level: u8) -> LineList {
        LineList { style, level }
    }

    #[test]
    fn levels_count_for_themselves() {
        let ordered = |level| item(ListStyle::Ordered, level);
        let bullet = item(ListStyle::Unordered, 1);
        let plain = LineList::default();
        let lines = [
            ordered(1),
            ordered(2),
            ordered(2),
            ordered(1),
            ordered(2),
            plain,
            ordered(1),
            bullet,
            ordered(1),
        ];
        let mut counter = ListCounter::default();
        let numbers = lines.map(|line| counter.next(line).unwrap_or(0));
        assert_eq!(numbers, [1, 1, 2, 2, 1, 0, 1, 1, 1]);
    }

    #[test]
    fn the_last_entry_holds_for_all_lines_behind_it() {
        let bullet = LineList::new(ListStyle::Unordered);
        let plain = LineList::default();
        assert_eq!(canonical_list(vec![plain; 3]), []);
        assert_eq!(canonical_list(vec![bullet; 3]), [bullet]);
        assert_eq!(canonical_list(vec![plain, bullet, bullet]), [plain, bullet]);
        assert_eq!(canonical_list(vec![bullet, plain]), [bullet, plain]);
        let text = TextData {
            list: vec![plain, bullet],
            ..TextData::default()
        };
        assert_eq!(
            [0, 1, 7].map(|at| text.list_of_line(at)),
            [plain, bullet, bullet]
        );
    }
}
