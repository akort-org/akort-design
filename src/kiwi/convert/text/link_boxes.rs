//! `hyperlinkBoxes`: where the linked parts of a stored text layout lie.
//!
//! Letters next to each other on one line that lead to the same place share one box, from the first of them to the own
//! advance of the last one and as high as their font. All 93 boxes of carbon and material3 are like that.

use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::TextLink;
use crate::kiwi::schema_table::KiwiValue;

use super::links;

struct LinkBox {
    line: usize,
    /// The place of the link among those of the text, from 1.
    id: usize,
    x: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

#[derive(Default)]
pub(in crate::kiwi::convert) struct LinkBoxes<'a> {
    links: Vec<&'a TextLink>,
    boxes: Vec<LinkBox>,
    is_open: bool,
}

impl<'a> LinkBoxes<'a> {
    /// Adds a letter of `line` that reaches from `x` to `right` and from `top` to `bottom`.
    pub(in crate::kiwi::convert) fn push(
        &mut self,
        link: Option<&'a TextLink>,
        line: usize,
        [x, right]: [f32; 2],
        [top, bottom]: [f32; 2],
    ) {
        let Some(link) = link else {
            self.is_open = false;
            return;
        };
        let known = self.links.iter().position(|known| *known == link);
        let id = known.unwrap_or(self.links.len()) + 1;
        if known.is_none() {
            self.links.push(link);
        }
        let open = self.boxes.last_mut().filter(|_| self.is_open);
        if let Some(open) = open.filter(|open| (open.line, open.id) == (line, id)) {
            open.x = open.x.min(x);
            open.right = open.right.max(right);
            open.top = open.top.min(top);
            open.bottom = open.bottom.max(bottom);
        } else {
            self.boxes.push(LinkBox {
                line,
                id,
                x,
                right,
                top,
                bottom,
            });
        }
        self.is_open = true;
    }

    /// `None` for a text without a link.
    pub(in crate::kiwi::convert) fn into_kiwi(self) -> DesignResult<Option<KiwiValue>> {
        let mut out = Vec::with_capacity(self.boxes.len());
        for found in &self.boxes {
            let bounds = [
                ("x", found.x),
                ("y", found.top),
                ("w", found.right - found.x),
                ("h", found.bottom - found.top),
            ];
            let bounds = bounds.map(|(key, value)| (key.to_owned(), KiwiValue::Float(value)));
            let KiwiValue::Object(mut fields) = links::to_wire(Some(self.links[found.id - 1]))?
            else {
                continue;
            };
            fields.remove("openInNewTab");
            let id = KiwiValue::Uint(found.id as u32);
            fields.extend(BTreeMap::from([
                ("bounds".to_owned(), KiwiValue::Object(bounds.into())),
                ("hyperlinkID".to_owned(), id),
            ]));
            out.push(KiwiValue::Object(fields));
        }
        Ok((!out.is_empty()).then_some(KiwiValue::Array(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::LinkTarget;

    #[test]
    fn a_link_has_one_box_on_each_line() {
        let link = |url: &str| TextLink {
            target: LinkTarget::Url(url.to_owned()),
            new_tab: true,
        };
        let (a, b) = (link("a"), link("b"));
        let mut boxes = LinkBoxes::default();
        for (at, link) in [Some(&a), Some(&a), Some(&b), None, Some(&a)]
            .into_iter()
            .enumerate()
        {
            let x = at as f32 * 10.0;
            boxes.push(link, 0, [x, x + 9.0], [1.0, 21.0]);
        }
        boxes.push(Some(&a), 1, [0.0, 9.0], [31.0, 51.0]);
        let boxes = boxes.into_kiwi().expect("wire").expect("boxes");
        let read = |found: &KiwiValue| {
            let of = |key: &str| found.field("bounds")?.field(key)?.as_f32();
            assert!(found.field("openInNewTab").is_none());
            let url = found.field("url").and_then(KiwiValue::as_str);
            (
                url.map(str::to_owned),
                found.field("hyperlinkID").and_then(KiwiValue::as_u32),
                ["x", "y", "w", "h"].map(|key| of(key).unwrap_or(f32::NAN)),
            )
        };
        let found: Vec<_> = boxes.as_array().expect("array").iter().map(read).collect();
        let entry = |url: &str, id, bounds| (Some(url.to_owned()), Some(id), bounds);
        assert_eq!(
            found,
            [
                entry("a", 1, [0.0, 1.0, 19.0, 20.0]),
                entry("b", 2, [20.0, 1.0, 9.0, 20.0]),
                entry("a", 1, [40.0, 1.0, 9.0, 20.0]),
                entry("a", 1, [0.0, 31.0, 9.0, 20.0]),
            ]
        );
    }
}
