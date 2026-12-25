use crate::error::DesignResult;
use crate::ir::{
    Align, AutoLayout, DecorationLength, DecorationStyle, GridPlacement, Justify, LayoutMode,
    LeadingTrim, LetterSpacing, LineHeight, LineList, ListStyle, NodeKind, NodeRecord, Padding,
    SizingMode, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration,
    TextRun, TextStyle, canonical_list, set_font_axis, set_opentype_feature,
};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;

impl<'a> Parser<'a> {
    pub(super) fn take_token_binding(&mut self, node: &mut NodeRecord, stored_key: &str) -> bool {
        let TokenKind::TokenRef(tok) = &self.peek().kind else {
            return false;
        };
        let tok = tok.clone();
        self.advance();
        node.variable_bindings
            .fields
            .insert(stored_key.to_owned(), tok);
        true
    }

    pub(super) fn apply_layout_node_attr(
        &mut self,
        node: &mut NodeRecord,
        key: &str,
    ) -> DesignResult<bool> {
        match key {
            "x" => node.transform.m02 = self.expect_f32("x")?,
            "y" => node.transform.m12 = self.expect_f32("y")?,
            "transform" => node.transform = self.parse_transform2d()?,
            "w" => match &self.peek().kind {
                TokenKind::Ident(s) if s == "fill" => {
                    self.advance();
                    node.layout_sizing_h = SizingMode::Fill;
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    node.layout_sizing_h = SizingMode::Hug;
                }
                _ => {
                    node.layout_sizing_h = SizingMode::Fixed;
                    if !self.take_token_binding(node, "width") {
                        node.width = self.expect_f32("width")?;
                    }
                }
            },
            "h" => match &self.peek().kind {
                TokenKind::Ident(s) if s == "fill" => {
                    self.advance();
                    node.layout_sizing_v = SizingMode::Fill;
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    node.layout_sizing_v = SizingMode::Hug;
                }
                _ => {
                    node.layout_sizing_v = SizingMode::Fixed;
                    if !self.take_token_binding(node, "height") {
                        node.height = self.expect_f32("height")?;
                    }
                }
            },
            "width" => node.width = self.expect_f32("width")?,
            "height" => node.height = self.expect_f32("height")?,
            "size" => {
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                    if !self.take_token_binding(node, "font_size") {
                        let sz = self.expect_f32("font size")?;
                        node.text
                            .get_or_insert_with(TextData::default)
                            .default_style
                            .font_size = sz;
                    }
                } else if !self.take_token_binding(node, "size") {
                    let sz = self.expect_f32("size")?;
                    node.width = sz;
                    node.height = sz;
                }
            }
            "rotation" | "rotate" => node.rotation = self.expect_f32("rotation")?,
            "flip-x" => node.flip_x = self.expect_bool("flip-x")?,
            "flip-y" => node.flip_y = self.expect_bool("flip-y")?,
            "matrix" => node.matrix = Some(self.parse_transform2d()?),
            "min-w" => {
                if !self.take_token_binding(node, "min_width") {
                    node.min_width = Some(self.expect_f32("min-w")?);
                }
            }
            "max-w" => {
                if !self.take_token_binding(node, "max_width") {
                    node.max_width = Some(self.expect_f32("max-w")?);
                }
            }
            "min-h" => {
                if !self.take_token_binding(node, "min_height") {
                    node.min_height = Some(self.expect_f32("min-h")?);
                }
            }
            "max-h" => {
                if !self.take_token_binding(node, "max_height") {
                    node.max_height = Some(self.expect_f32("max-h")?);
                }
            }
            "constraints-h" => node.constraints.horizontal = self.parse_constraint_axis()?,
            "constraints-v" => node.constraints.vertical = self.parse_constraint_axis()?,
            "constraints" => {
                self.expect_token(TokenKind::LBracket, "`[`")?;
                node.constraints.horizontal = self.parse_constraint_axis()?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                node.constraints.vertical = self.parse_constraint_axis()?;
                self.expect_token(TokenKind::RBracket, "`]`")?;
            }
            "grow" => node.layout_grow = self.expect_f32("grow")?,
            "align-self" => node.align_self = Some(self.parse_align()?),
            "position" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("position")?;
                match s.as_str() {
                    "absolute" => node.layout_positioning_absolute = true,
                    "auto" | "relative" => node.layout_positioning_absolute = false,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown position `{s}`"),
                            Some("expected `absolute` or `auto`"),
                        ));
                    }
                }
            }
            "absolute" => node.layout_positioning_absolute = self.expect_bool("absolute")?,
            "grid-row" => {
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .row = Some(self.expect_u32("grid-row")?);
            }
            "grid-col" => {
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .col = Some(self.expect_u32("grid-col")?);
            }
            "row-span" => {
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .row_span = self.expect_u32("row-span")?;
            }
            "col-span" => {
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .col_span = self.expect_u32("col-span")?;
            }
            "grid-align-x" => {
                let align = self.parse_grid_child_align()?;
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .grid_child_horizontal_align = Some(align);
            }
            "grid-align-y" => {
                let align = self.parse_grid_child_align()?;
                node.grid_placement
                    .get_or_insert_with(GridPlacement::default)
                    .grid_child_vertical_align = Some(align);
            }
            "layout" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("layout mode")?;
                let mode = match s.as_str() {
                    "none" => LayoutMode::None,
                    "row" | "horizontal" => LayoutMode::Horizontal,
                    "column" | "col" | "vertical" => LayoutMode::Vertical,
                    "grid" => LayoutMode::Grid,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown layout mode `{s}`"),
                            Some("expected row, column, grid, or none"),
                        ));
                    }
                };
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .mode = mode;
                node.explicit_layout.mode = true;
            }
            "wrap" => {
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .wrap = self.expect_bool("wrap")?;
            }
            "justify" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("justify")?;
                let j = match s.as_str() {
                    "start" => Justify::Start,
                    "center" => Justify::Center,
                    "end" => Justify::End,
                    "between" | "space-between" => Justify::SpaceBetween,
                    "around" | "space-around" => Justify::SpaceAround,
                    "evenly" | "space-evenly" => Justify::SpaceEvenly,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown justify `{s}`"),
                            Some("expected start, center, end, between, around, or evenly"),
                        ));
                    }
                };
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .justify = j;
            }
            "items" | "align-items" => {
                let a = self.parse_align()?;
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .align_items = a;
            }
            "align-content" => {
                let a = self.parse_align()?;
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .align_content = Some(a);
            }
            "gap" => {
                if !self.take_token_binding(node, "gap") {
                    let g = self.expect_f32("gap")?;
                    node.auto_layout.get_or_insert_with(AutoLayout::default).gap = g;
                    node.explicit_layout.gap = true;
                }
            }
            "row-gap" | "counter-gap" => {
                if !self.take_token_binding(node, "counter_axis_spacing") {
                    let g = self.expect_f32("row-gap")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .counter_axis_spacing = Some(g);
                }
            }
            "p" => {
                if !self.take_token_binding(node, "padding") {
                    let v = self.expect_f32("padding")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .padding = Padding::uniform(v);
                    node.explicit_layout.padding_top = true;
                    node.explicit_layout.padding_right = true;
                    node.explicit_layout.padding_bottom = true;
                    node.explicit_layout.padding_left = true;
                }
            }
            "px" => {
                if !self.take_token_binding(node, "padding_x") {
                    let v = self.expect_f32("horizontal padding")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.padding.left = v;
                    al.padding.right = v;
                    node.explicit_layout.padding_left = true;
                    node.explicit_layout.padding_right = true;
                }
            }
            "py" => {
                if !self.take_token_binding(node, "padding_y") {
                    let v = self.expect_f32("vertical padding")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.padding.top = v;
                    al.padding.bottom = v;
                    node.explicit_layout.padding_top = true;
                    node.explicit_layout.padding_bottom = true;
                }
            }
            "pt" => {
                if !self.take_token_binding(node, "padding_top") {
                    let v = self.expect_f32("padding top")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .padding
                        .top = v;
                    node.explicit_layout.padding_top = true;
                }
            }
            "pr" => {
                if !self.take_token_binding(node, "padding_right") {
                    let v = self.expect_f32("padding right")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .padding
                        .right = v;
                    node.explicit_layout.padding_right = true;
                }
            }
            "pb" => {
                if !self.take_token_binding(node, "padding_bottom") {
                    let v = self.expect_f32("padding bottom")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .padding
                        .bottom = v;
                    node.explicit_layout.padding_bottom = true;
                }
            }
            "pl" => {
                if !self.take_token_binding(node, "padding_left") {
                    let v = self.expect_f32("padding left")?;
                    node.auto_layout
                        .get_or_insert_with(AutoLayout::default)
                        .padding
                        .left = v;
                    node.explicit_layout.padding_left = true;
                }
            }
            "padding" => {
                let vals = self.parse_f32_array(4, "padding")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.top = vals[0];
                al.padding.right = vals[1];
                al.padding.bottom = vals[2];
                al.padding.left = vals[3];
                node.explicit_layout.padding_top = true;
                node.explicit_layout.padding_right = true;
                node.explicit_layout.padding_bottom = true;
                node.explicit_layout.padding_left = true;
            }
            "reverse-z" => {
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .reverse_z_index = self.expect_bool("reverse-z")?;
            }
            "strokes-in-layout" => {
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .strokes_included_in_layout = self.expect_bool("strokes-in-layout")?;
            }
            "cols" | "grid-cols" => {
                let tracks = self.parse_grid_track_list()?;
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .grid_columns = tracks;
            }
            "rows" | "grid-rows" => {
                let tracks = self.parse_grid_track_list()?;
                node.auto_layout
                    .get_or_insert_with(AutoLayout::default)
                    .grid_rows = tracks;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// One word for every line, or a word and a level for each line in brackets.
    pub(super) fn parse_list(&mut self) -> DesignResult<Vec<LineList>> {
        if self.peek().kind != TokenKind::LBracket {
            return Ok(canonical_list(vec![self.parse_line_list("every line")?]));
        }
        self.advance();
        let mut lines = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            let line = format!("line {}", lines.len() + 1);
            lines.push(self.parse_line_list(&line)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        // The entries beyond the last line are looked for once the whole text is known.
        self.list_entries = lines.len();
        Ok(canonical_list(lines))
    }

    fn parse_line_list(&mut self, line: &str) -> DesignResult<LineList> {
        let tok = self.peek().clone();
        let word = self.expect_ident("list style")?;
        let mut list = LineList::new(match word.as_str() {
            "none" => ListStyle::None,
            "ordered" => ListStyle::Ordered,
            "unordered" => ListStyle::Unordered,
            _ => {
                let message = format!("unknown list style `{word}` for {line}");
                let hint = "expected none, ordered or unordered, with an optional level like `unordered 2`";
                return Err(self.error_at(&tok, message, Some(hint)));
            }
        });
        if matches!(self.peek().kind, TokenKind::Number(_)) {
            let tok = self.peek().clone();
            let level = self.expect_u32("list level")?;
            let least = u32::from(list.level);
            list.level = u8::try_from(level)
                .ok()
                .filter(|_| level >= least)
                .ok_or_else(|| {
                    let message = format!("list level {level} of {line} is out of range");
                    self.error_at(&tok, message, Some("the outermost items have level 1"))
                })?;
        }
        Ok(list)
    }

    pub(super) fn parse_text_align(&mut self) -> DesignResult<TextAlign> {
        let tok = self.peek().clone();
        let s = self.expect_ident("text align")?;
        Ok(match s.as_str() {
            "left" => TextAlign::Left,
            "center" => TextAlign::Center,
            "right" => TextAlign::Right,
            "justified" | "justify" => TextAlign::Justified,
            _ => return Err(self.error_at(&tok, format!("unknown text align `{s}`"), None)),
        })
    }

    pub(super) fn parse_text_align_vertical(&mut self) -> DesignResult<TextAlignVertical> {
        let tok = self.peek().clone();
        let s = self.expect_ident("vertical text align")?;
        Ok(match s.as_str() {
            "top" => TextAlignVertical::Top,
            "center" => TextAlignVertical::Center,
            "bottom" => TextAlignVertical::Bottom,
            _ => {
                let message = format!("unknown vertical text align `{s}`");
                return Err(self.error_at(&tok, message, None));
            }
        })
    }

    pub(super) fn apply_text_node_attr(
        &mut self,
        node: &mut NodeRecord,
        key: &str,
        key_tok: &Token,
    ) -> DesignResult<()> {
        match key {
            "align" => {
                node.text.get_or_insert_with(TextData::default).align = self.parse_text_align()?;
            }
            "align-v" => {
                node.text
                    .get_or_insert_with(TextData::default)
                    .align_vertical = self.parse_text_align_vertical()?;
            }
            "auto-resize" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text auto-resize")?;
                let r = match s.as_str() {
                    "none" => TextAutoResize::None,
                    "width-and-height" => TextAutoResize::WidthAndHeight,
                    "height" => TextAutoResize::Height,
                    "truncate" => TextAutoResize::Truncate,
                    "height-truncate" => TextAutoResize::TruncateHeight,
                    "width-and-height-truncate" => TextAutoResize::TruncateWidthAndHeight,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown auto-resize `{s}`"),
                            None,
                        ));
                    }
                };
                node.text.get_or_insert_with(TextData::default).auto_resize = r;
            }
            "paragraph-spacing" => {
                let v = self.expect_f32("paragraph-spacing")?;
                node.text
                    .get_or_insert_with(TextData::default)
                    .paragraph_spacing = v;
            }
            "hanging-punctuation" => {
                let hangs = self.expect_bool("hanging-punctuation")?;
                let text = node.text.get_or_insert_with(TextData::default);
                text.hanging_punctuation = hangs;
            }
            "paragraph-indent" => {
                let v = self.expect_f32("paragraph-indent")?;
                node.text
                    .get_or_insert_with(TextData::default)
                    .paragraph_indent = v;
            }
            "list" => {
                let list = self.parse_list()?;
                node.text.get_or_insert_with(TextData::default).list = list;
            }
            "max-lines" => {
                let v = self.expect_u32("max-lines")?;
                node.text.get_or_insert_with(TextData::default).max_lines = Some(v);
            }
            "link" | "link-to" | "link-new-tab"
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) =>
            {
                self.parse_link_word(key, key_tok)?;
            }
            _ => {
                let text = node.text.get_or_insert_with(TextData::default);
                if !self.apply_text_style_attr(&mut text.default_style, key)? {
                    if !matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                        node.text = None;
                    }
                    return Err(self.error_at(key_tok, format!("unknown attribute `{key}`"), None));
                }
            }
        }
        Ok(())
    }

    fn parse_grid_child_align(&mut self) -> DesignResult<Align> {
        let tok = self.peek().clone();
        let s = self.expect_ident("grid child alignment")?;
        match s.as_str() {
            "start" => Ok(Align::Start),
            "center" => Ok(Align::Center),
            "end" => Ok(Align::End),
            "stretch" => Ok(Align::Stretch),
            _ => Err(self.error_at(
                &tok,
                format!("unknown grid child alignment `{s}`"),
                Some("expected start, center, end, or stretch"),
            )),
        }
    }

    pub(super) fn parse_line_height(&mut self) -> DesignResult<LineHeight> {
        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "auto") {
            self.advance();
            return Ok(LineHeight::Auto);
        }
        let v = self.expect_f32("line-height")?;
        if self.peek().kind == TokenKind::Percent {
            self.advance();
            Ok(LineHeight::Percent(v))
        } else {
            Ok(LineHeight::Pixels(v))
        }
    }

    pub(super) fn parse_letter_spacing(&mut self) -> DesignResult<LetterSpacing> {
        let v = self.expect_f32("letter-spacing")?;
        if self.peek().kind == TokenKind::Percent {
            self.advance();
            Ok(LetterSpacing::Percent(v))
        } else {
            Ok(LetterSpacing::Pixels(v))
        }
    }

    fn parse_decoration_length(&mut self, what: &str) -> DesignResult<DecorationLength> {
        let value = self.expect_f32(what)?;
        if self.peek().kind == TokenKind::Percent {
            self.advance();
            Ok(DecorationLength::Percent(value))
        } else {
            Ok(DecorationLength::Pixels(value))
        }
    }

    pub(super) fn apply_text_style_attr(
        &mut self,
        ts: &mut TextStyle,
        key: &str,
    ) -> DesignResult<bool> {
        match key {
            "font" => ts.font.family = self.expect_string("font family")?,
            "font-style" => ts.font.style = self.expect_string("font style")?,
            "weight" => {
                let w = self.expect_u32("font weight")?;
                ts.font.weight = u16::try_from(w).unwrap_or(u16::MAX);
            }
            "axes" => {
                self.expect_token(TokenKind::LBrace, "`{`")?;
                while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                    let tag_tok = self.peek().clone();
                    let tag = self.expect_ident_or_string("font axis tag")?;
                    if tag.len() != 4 || !tag.is_ascii() {
                        let hint = Some("a font axis has a tag of four letters, like slnt");
                        return Err(self.error_at(
                            &tag_tok,
                            format!("invalid font axis `{tag}`"),
                            hint,
                        ));
                    }
                    if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                        self.advance();
                    }
                    let value = self.expect_f32("font axis value")?;
                    set_font_axis(ts, &tag, value);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    }
                }
                self.expect_token(TokenKind::RBrace, "`}`")?;
            }
            "italic" => ts.font.italic = self.expect_bool("italic")?,
            "size" => ts.font_size = self.expect_f32("font size")?,
            "line-height" => ts.line_height = self.parse_line_height()?,
            "letter-spacing" => ts.letter_spacing = self.parse_letter_spacing()?,
            "color" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    ts.color_token = Some(tok);
                } else {
                    ts.color = Some(self.expect_color()?);
                }
            }
            "color-token" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    ts.color_token = Some(tok);
                } else {
                    ts.color_token = Some(self.expect_string("color token")?);
                }
            }
            "case" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text case")?;
                ts.text_case = match s.as_str() {
                    "original" => TextCase::Original,
                    "upper" => TextCase::Upper,
                    "lower" => TextCase::Lower,
                    "title" => TextCase::Title,
                    "small-caps" => TextCase::SmallCaps,
                    "small-caps-forced" => TextCase::SmallCapsForced,
                    _ => {
                        return Err(self.error_at(&tok, format!("unknown text case `{s}`"), None));
                    }
                };
            }
            "decoration" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text decoration")?;
                ts.decoration = match s.as_str() {
                    "none" => TextDecoration::None,
                    "underline" => TextDecoration::Underline,
                    "strikethrough" => TextDecoration::Strikethrough,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown text decoration `{s}`"),
                            None,
                        ));
                    }
                };
            }
            "decoration-style" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("decoration style")?;
                ts.decoration_look.style = match s.as_str() {
                    "solid" => DecorationStyle::Solid,
                    "dotted" => DecorationStyle::Dotted,
                    "wavy" => DecorationStyle::Wavy,
                    _ => {
                        let hint = Some("expected solid, dotted or wavy");
                        let message = format!("unknown decoration style `{s}`");
                        return Err(self.error_at(&tok, message, hint));
                    }
                };
            }
            "decoration-thickness" => {
                ts.decoration_look.thickness = Some(self.parse_decoration_length(key)?);
            }
            "underline-offset" => {
                ts.decoration_look.offset = Some(self.parse_decoration_length(key)?);
            }
            "decoration-color" => ts.decoration_look.color = Some(self.expect_color()?),
            "skip-ink" => ts.decoration_look.skip_ink = Some(self.expect_bool("skip-ink")?),
            "leading-trim" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("leading trim")?;
                ts.leading_trim = match s.as_str() {
                    "none" => LeadingTrim::None,
                    "cap-height" => LeadingTrim::CapHeight,
                    _ => {
                        let hint = Some("expected none or cap-height");
                        let message = format!("unknown leading trim `{s}`");
                        return Err(self.error_at(&tok, message, hint));
                    }
                };
            }
            "opentype" => {
                self.expect_token(TokenKind::LBrace, "`{`")?;
                while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                    let tag = self.expect_ident_or_string("opentype feature tag")?;
                    if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                        self.advance();
                    }
                    let val = self.expect_u32("opentype feature value")?;
                    set_opentype_feature(&mut ts.opentype_features, &tag, val);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    }
                }
                self.expect_token(TokenKind::RBrace, "`}`")?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn parse_text_span(
        &mut self,
        text: &mut TextData,
        span_tok: &Token,
    ) -> DesignResult<()> {
        let mut start_opt: Option<usize> = None;
        let mut end_opt: Option<usize> = None;
        let mut style = if matches!(self.peek().kind, TokenKind::StringLit(_)) {
            let chunk = self.expect_string("span text")?;
            let start = text.content.len();
            text.content.push_str(&chunk);
            let end = text.content.len();
            start_opt = Some(start);
            end_opt = Some(end);
            text.default_style.clone()
        } else {
            TextStyle::default()
        };

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "start" => start_opt = Some(self.expect_u32("span start")? as usize),
                "end" => end_opt = Some(self.expect_u32("span end")? as usize),
                _ => {
                    if !self.parse_link_word(&key, &key_tok)?
                        && !self.apply_text_style_attr(&mut style, &key)?
                    {
                        return Err(self.error_at(
                            &key_tok,
                            format!("unknown `span` attribute `{key}`"),
                            None,
                        ));
                    }
                }
            }
        }

        if let Some(link) = self.take_link(style.link.as_ref())? {
            style.link = link.link().cloned();
        }

        let start = start_opt.ok_or_else(|| {
            self.error_at(
                span_tok,
                "`span` requires either inline text or `start=...` and `end=...`",
                None,
            )
        })?;
        let end =
            end_opt.ok_or_else(|| self.error_at(span_tok, "`span` requires `end=...`", None))?;

        if start > end
            || end > text.content.len()
            || !text.content.is_char_boundary(start)
            || !text.content.is_char_boundary(end)
        {
            return Err(self.error_at(
                span_tok,
                format!(
                    "invalid span byte range [{start}..{end}] for text of length {}",
                    text.content.len()
                ),
                None,
            ));
        }

        text.runs.push(TextRun { start, end, style });
        Ok(())
    }
}
