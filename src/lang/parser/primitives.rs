use crate::error::{DesignError, DesignResult, ParseDiagnostic};
use crate::ir::{
    Align, BlendMode, ColorRgba, ConstraintAxis, GridTrack, MaskKind, NodeKind, StrokeAlign,
    Transform2D, normalize_f32,
};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;
use super::color_refs::explain_faded;

static EOF_TOKEN: Token = Token {
    kind: TokenKind::Eof,
    start_byte: 0,
    end_byte: 0,
    line: 1,
    col: 1,
};

impl<'a> Parser<'a> {
    pub(super) fn parse_transform2d(&mut self) -> DesignResult<Transform2D> {
        let vals = self.parse_f32_array(6, "transform")?;
        Ok(Transform2D {
            m00: vals[0],
            m01: vals[1],
            m02: vals[2],
            m10: vals[3],
            m11: vals[4],
            m12: vals[5],
        })
    }

    pub(super) fn parse_f32_array(
        &mut self,
        expected_len: usize,
        label: &str,
    ) -> DesignResult<Vec<f32>> {
        let start = self.peek().clone();
        let vals = self.parse_f32_list(label)?;
        if vals.len() != expected_len {
            return Err(self.error_at(
                &start,
                format!(
                    "`{label}` expects {expected_len} numbers, found {}",
                    vals.len()
                ),
                None,
            ));
        }
        Ok(vals)
    }

    pub(super) fn parse_f32_list(&mut self, label: &str) -> DesignResult<Vec<f32>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_f32(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    pub(super) fn parse_string_array(&mut self, label: &str) -> DesignResult<Vec<String>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_string(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    pub(super) fn parse_u32_array(&mut self, label: &str) -> DesignResult<Vec<u32>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_u32(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    pub(super) fn parse_grid_track_list(&mut self) -> DesignResult<Vec<GridTrack>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut tracks = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            let tok = self.peek().clone();
            match &tok.kind {
                TokenKind::Ident(s) if s == "auto" => {
                    self.advance();
                    tracks.push(GridTrack::Auto);
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    tracks.push(GridTrack::Hug);
                }
                TokenKind::Number(_) => {
                    let v = self.expect_f32("grid track")?;
                    if matches!(&self.peek().kind, TokenKind::Ident(u) if u == "fr") {
                        self.advance();
                        tracks.push(GridTrack::Fr(v));
                    } else {
                        if matches!(&self.peek().kind, TokenKind::Ident(u) if u == "px") {
                            self.advance();
                        }
                        tracks.push(GridTrack::Fixed(v));
                    }
                }
                _ => {
                    return Err(self.error_at(
                        &tok,
                        format!("expected grid track, found `{}`", token_desc(&tok.kind)),
                        Some("expected a number, `<n>fr`, `auto`, or `hug`"),
                    ));
                }
            }
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(tracks)
    }

    pub(super) fn parse_constraint_axis(&mut self) -> DesignResult<ConstraintAxis> {
        let tok = self.peek().clone();
        let s = self.expect_ident("constraint axis")?;
        match s.as_str() {
            "min" => Ok(ConstraintAxis::Min),
            "center" => Ok(ConstraintAxis::Center),
            "max" => Ok(ConstraintAxis::Max),
            "stretch" => Ok(ConstraintAxis::Stretch),
            "scale" => Ok(ConstraintAxis::Scale),
            _ => Err(self.error_at(
                &tok,
                format!("unknown constraint `{s}`"),
                Some("expected min, center, max, stretch, or scale"),
            )),
        }
    }

    pub(super) fn parse_align(&mut self) -> DesignResult<Align> {
        let tok = self.peek().clone();
        let s = self.expect_ident("align")?;
        match s.as_str() {
            "start" => Ok(Align::Start),
            "center" => Ok(Align::Center),
            "end" => Ok(Align::End),
            "stretch" => Ok(Align::Stretch),
            "baseline" => Ok(Align::Baseline),
            "between" | "space-between" => Ok(Align::SpaceBetween),
            _ => Err(self.error_at(
                &tok,
                format!("unknown alignment `{s}`"),
                Some("expected start, center, end, stretch, baseline, or between"),
            )),
        }
    }

    pub(super) fn parse_stroke_align(&mut self) -> DesignResult<StrokeAlign> {
        let tok = self.peek().clone();
        let s = self.expect_ident("stroke align")?;
        match s.as_str() {
            "inside" => Ok(StrokeAlign::Inside),
            "center" => Ok(StrokeAlign::Center),
            "outside" => Ok(StrokeAlign::Outside),
            _ => Err(self.error_at(
                &tok,
                format!("unknown stroke align `{s}`"),
                Some("expected inside, center, or outside"),
            )),
        }
    }

    pub(super) fn expect_token(&mut self, expected: TokenKind, label: &str) -> DesignResult<Token> {
        let tok = self.peek().clone();
        if tok.kind == expected {
            self.advance();
            Ok(tok)
        } else {
            Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            ))
        }
    }

    pub(super) fn expect_ident(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    pub(super) fn expect_string(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected string literal for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    pub(super) fn expect_ident_or_string(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) | TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    pub(super) fn expect_style_ref(&mut self) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StyleRef(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected `@style` reference, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    pub(super) fn is_color_start(&self) -> bool {
        matches!(self.peek().kind, TokenKind::HexColor(_))
            || (matches!(&self.peek().kind, TokenKind::Ident(s) if s == "rgba")
                && self.peek_at(1).kind == TokenKind::LParen)
    }

    pub(super) fn expect_color(&mut self) -> DesignResult<ColorRgba> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::HexColor(hex) => {
                let hex = hex.clone();
                self.advance();
                ColorRgba::from_hex(&hex)
                    .ok_or_else(|| self.error_at(&tok, format!("invalid hex color `{hex}`"), None))
            }
            TokenKind::Ident(s) if s == "rgba" && self.peek_at(1).kind == TokenKind::LParen => {
                self.advance();
                self.expect_token(TokenKind::LParen, "`(`")?;
                let r = self.expect_f32("rgba red channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let g = self.expect_f32("rgba green channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let b = self.expect_f32("rgba blue channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let a = self.expect_f32("rgba alpha channel")?;
                self.expect_token(TokenKind::RParen, "`)`")?;
                Ok(ColorRgba::new(r, g, b, a))
            }
            _ => Err(self.diagnostic(
                &tok,
                format!("expected color, found `{}`", token_desc(&tok.kind)),
                Some("use #rgb, #rgba, #rrggbb, #rrggbbaa, or rgba(r, g, b, a)"),
            )),
        }
    }

    pub(super) fn expect_f32(&mut self, label: &str) -> DesignResult<f32> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Number(n) => {
                self.advance();
                let raw = &self.source[tok.start_byte..tok.end_byte];
                let v = raw.parse::<f32>().unwrap_or(n as f32);
                if !v.is_finite() {
                    return Err(self.error_at(
                        &tok,
                        format!("non-finite f32 value for {label}"),
                        None,
                    ));
                }
                Ok(normalize_f32(v))
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected number for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    pub(super) fn expect_u32(&mut self, label: &str) -> DesignResult<u32> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Number(n)
                if (0.0..=f64::from(u32::MAX)).contains(&n) && n.fract() == 0.0 =>
            {
                self.advance();
                Ok(n as u32)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected non-negative integer for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    pub(super) fn expect_bool(&mut self, label: &str) -> DesignResult<bool> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) if s == "true" => {
                self.advance();
                Ok(true)
            }
            TokenKind::Ident(s) if s == "false" => {
                self.advance();
                Ok(false)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected `true` or `false` for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    /// One of the words of a table of values with their names in a `.fig` and in the language.
    pub(super) fn expect_word<T: Copy>(
        &mut self,
        label: &str,
        table: &[(T, &str, &str)],
    ) -> DesignResult<T> {
        let tok = self.peek().clone();
        let found = self.expect_ident(label)?;
        if let Some((value, ..)) = table.iter().find(|(_, _, word)| *word == found) {
            return Ok(*value);
        }
        let words: Vec<_> = table.iter().map(|(_, _, word)| *word).collect();
        let hint = format!("expected {}", words.join(", "));
        Err(self.error_at(&tok, format!("unknown {label} `{found}`"), Some(&hint)))
    }

    pub(super) fn enter_depth(&mut self) -> DesignResult<()> {
        self.depth += 1;
        if self.depth > self.limits.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: self.depth as u64,
                max: self.limits.max_ast_depth as u64,
            });
        }
        Ok(())
    }

    pub(super) fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub(super) fn is_attr_start(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Ident(_))
            && matches!(self.peek_at(1).kind, TokenKind::Eq)
    }

    pub(super) fn is_ident_or_string_attr_start(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Ident(_) | TokenKind::StringLit(_)
        ) && matches!(self.peek_at(1).kind, TokenKind::Eq)
    }

    pub(super) fn is_eof(&self) -> bool {
        self.peek().kind == TokenKind::Eof
    }

    pub(super) fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .unwrap_or(&EOF_TOKEN)
    }

    pub(super) fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos.saturating_add(offset))
            .or_else(|| self.tokens.last())
            .unwrap_or(&EOF_TOKEN)
    }

    pub(super) fn advance(&mut self) -> &Token {
        let idx = self.pos.min(self.tokens.len().saturating_sub(1));
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        self.tokens.get(idx).unwrap_or(&EOF_TOKEN)
    }

    pub(super) fn prev_end_byte(&self) -> usize {
        if self.pos > 0 {
            self.tokens[self.pos - 1].end_byte
        } else {
            0
        }
    }

    pub(super) fn prev_line(&self) -> u32 {
        if self.pos > 0 {
            self.tokens[self.pos - 1].line
        } else {
            0
        }
    }

    pub(super) fn expect_ident_str(&self, tok: &Token) -> DesignResult<String> {
        match &tok.kind {
            TokenKind::Ident(s) => Ok(s.clone()),
            _ => Err(self.error_at(
                tok,
                format!("expected identifier, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    pub(super) fn error_at(
        &self,
        tok: &Token,
        message: impl Into<String>,
        hint: Option<&str>,
    ) -> DesignError {
        self.diagnostic(tok, explain_faded(&tok.kind, message.into()), hint)
    }

    /// An error whose message stands as it is, also at a faded reference.
    pub(super) fn diagnostic(
        &self,
        tok: &Token,
        message: String,
        hint: Option<&str>,
    ) -> DesignError {
        DesignError::Parse(Box::new(ParseDiagnostic {
            file: self.file.clone(),
            line: tok.line,
            col: tok.col,
            span: (tok.start_byte, tok.end_byte),
            message,
            hint: hint.map(ToOwned::to_owned),
        }))
    }

    pub(super) fn expect_blend_mode(&mut self, label: &str) -> DesignResult<BlendMode> {
        let tok = self.peek().clone();
        let s = self.expect_ident(label)?;
        parse_blend_mode(&s)
            .ok_or_else(|| self.error_at(&tok, format!("unknown blend mode `{s}`"), None))
    }
}

pub(super) fn is_node_keyword(kw: &str) -> bool {
    parse_node_keyword(kw).is_some()
}

pub(super) fn parse_node_keyword(kw: &str) -> Option<(NodeKind, bool)> {
    match kw {
        "section" => Some((NodeKind::Section, false)),
        "component" => Some((NodeKind::Component, false)),
        "component-set" => Some((NodeKind::ComponentSet, false)),
        "artboard" => Some((NodeKind::Frame, true)),
        "frame" => Some((NodeKind::Frame, false)),
        "group" => Some((NodeKind::Group, false)),
        "boolean" => Some((NodeKind::BooleanOperation, false)),
        "rect" => Some((NodeKind::Rectangle, false)),
        "rounded-rect" => Some((NodeKind::RoundedRectangle, false)),
        "ellipse" => Some((NodeKind::Ellipse, false)),
        "line" => Some((NodeKind::Line, false)),
        "polygon" => Some((NodeKind::Polygon, false)),
        "star" => Some((NodeKind::Star, false)),
        "vector" => Some((NodeKind::Vector, false)),
        "text" => Some((NodeKind::Text, false)),
        "text-path" => Some((NodeKind::TextPath, false)),
        "slice" => Some((NodeKind::Slice, false)),
        "icon" => Some((NodeKind::Icon, false)),
        "image" => Some((NodeKind::Image, false)),
        "instance" => Some((NodeKind::Instance, false)),
        _ => None,
    }
}

pub(super) fn parse_mask_kind(s: &str) -> Option<MaskKind> {
    match s {
        "alpha" => Some(MaskKind::Alpha),
        "vector" => Some(MaskKind::Vector),
        "luminance" => Some(MaskKind::Luminance),
        _ => None,
    }
}

pub(super) fn parse_blend_mode(s: &str) -> Option<BlendMode> {
    match s {
        "pass-through" => Some(BlendMode::PassThrough),
        "normal" => Some(BlendMode::Normal),
        "darken" => Some(BlendMode::Darken),
        "multiply" => Some(BlendMode::Multiply),
        "linear-burn" => Some(BlendMode::LinearBurn),
        "color-burn" => Some(BlendMode::ColorBurn),
        "lighten" => Some(BlendMode::Lighten),
        "screen" => Some(BlendMode::Screen),
        "linear-dodge" => Some(BlendMode::LinearDodge),
        "color-dodge" => Some(BlendMode::ColorDodge),
        "overlay" => Some(BlendMode::Overlay),
        "soft-light" => Some(BlendMode::SoftLight),
        "hard-light" => Some(BlendMode::HardLight),
        "difference" => Some(BlendMode::Difference),
        "exclusion" => Some(BlendMode::Exclusion),
        "hue" => Some(BlendMode::Hue),
        "saturation" => Some(BlendMode::Saturation),
        "color" => Some(BlendMode::Color),
        "luminosity" => Some(BlendMode::Luminosity),
        _ => None,
    }
}

pub(super) fn token_desc(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(s) => s.clone(),
        TokenKind::StringLit(s) => format!("\"{s}\""),
        TokenKind::Number(n) => format!("{n}"),
        TokenKind::HexColor(h) => h.clone(),
        TokenKind::TokenRef(t) => format!("${t}"),
        TokenKind::FadedTokenRef { name, alpha } => alpha.authored(name),
        TokenKind::StyleRef(s) => format!("@{s}"),
        TokenKind::LBrace => "{".to_owned(),
        TokenKind::RBrace => "}".to_owned(),
        TokenKind::LBracket => "[".to_owned(),
        TokenKind::RBracket => "]".to_owned(),
        TokenKind::LParen => "(".to_owned(),
        TokenKind::RParen => ")".to_owned(),
        TokenKind::Eq => "=".to_owned(),
        TokenKind::Comma => ",".to_owned(),
        TokenKind::Colon => ":".to_owned(),
        TokenKind::Percent => "%".to_owned(),
        TokenKind::Eof => "end of file".to_owned(),
    }
}
