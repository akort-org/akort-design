use std::ops::Range;

use crate::error::{DesignError, DesignResult, ParseDiagnostic};
use crate::ir::TokenAlpha;
use crate::limits::DesignLimits;

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    StringLit(String),
    Number(f64),
    HexColor(String),
    TokenRef(String),
    /// A colour token with an alpha: `$brand/20%`.
    FadedTokenRef {
        name: String,
        alpha: TokenAlpha,
    },
    StyleRef(String),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Eq,
    Comma,
    Colon,
    Percent,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub start_byte: usize,
    pub end_byte: usize,
    pub line: u32,
    pub col: u32,
}

pub fn lex(source: &str, file: Option<&str>) -> DesignResult<Vec<Token>> {
    lex_with_limits(source, file, &DesignLimits::default())
}

pub fn lex_with_limits(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<Vec<Token>> {
    lex_all(source, file, limits).map(|(tokens, _)| tokens)
}

/// Byte ranges of every comment in `source`, in source order; a line comment ends before its line break.
///
/// # Errors
/// As [`lex_with_limits`].
pub fn comment_spans(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<Vec<Range<usize>>> {
    lex_all(source, file, limits).map(|(_, comments)| comments)
}

fn lex_all(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<(Vec<Token>, Vec<Range<usize>>)> {
    let limits = limits.clamped_to_hard_ceilings();
    if source.len() > limits.max_source_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            actual: source.len() as u64,
            max: limits.max_source_bytes as u64,
        });
    }
    let mut lexer = Lexer {
        src: source,
        bytes: source.as_bytes(),
        file: file.map(ToOwned::to_owned),
        pos: 0,
        line: 1,
        col: 1,
        comments: Vec::new(),
    };
    let tokens = lexer.tokenize()?;
    Ok((tokens, lexer.comments))
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    file: Option<String>,
    pos: usize,
    line: u32,
    col: u32,
    comments: Vec<Range<usize>>,
}

impl<'a> Lexer<'a> {
    fn tokenize(&mut self) -> DesignResult<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            let start_byte = self.pos;
            let line = self.line;
            let col = self.col;

            let Some(&b) = self.bytes.get(self.pos) else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    start_byte,
                    end_byte: start_byte,
                    line,
                    col,
                });
                return Ok(tokens);
            };

            let kind = match b {
                b'{' => {
                    self.advance_ascii();
                    TokenKind::LBrace
                }
                b'}' => {
                    self.advance_ascii();
                    TokenKind::RBrace
                }
                b'[' => {
                    self.advance_ascii();
                    TokenKind::LBracket
                }
                b']' => {
                    self.advance_ascii();
                    TokenKind::RBracket
                }
                b'(' => {
                    self.advance_ascii();
                    TokenKind::LParen
                }
                b')' => {
                    self.advance_ascii();
                    TokenKind::RParen
                }
                b'=' => {
                    self.advance_ascii();
                    TokenKind::Eq
                }
                b',' => {
                    self.advance_ascii();
                    TokenKind::Comma
                }
                b':' => {
                    self.advance_ascii();
                    TokenKind::Colon
                }
                b'%' => {
                    self.advance_ascii();
                    TokenKind::Percent
                }
                b'"' => self.lex_string(start_byte, line, col)?,
                b'#' => self.lex_hex_color(start_byte, line, col)?,
                b'$' => self.lex_prefixed_ref(start_byte, line, col, true)?,
                b'@' => self.lex_prefixed_ref(start_byte, line, col, false)?,
                b'0'..=b'9' => self.lex_number(start_byte, line, col)?,
                b'-' | b'+' if self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit) => {
                    self.lex_number(start_byte, line, col)?
                }
                b if b.is_ascii_alphabetic() || b == b'_' => self.lex_ident(),
                _ => {
                    let ch = self.peek_char().unwrap_or('\0');
                    let end = start_byte + ch.len_utf8();
                    return Err(self.error(
                        line,
                        col,
                        (start_byte, end),
                        format!("unexpected character `{ch}`"),
                        None,
                    ));
                }
            };

            tokens.push(Token {
                kind,
                start_byte,
                end_byte: self.pos,
                line,
                col,
            });
        }
    }

    fn skip_ws_and_comments(&mut self) -> DesignResult<()> {
        loop {
            while let Some(&b) = self.bytes.get(self.pos) {
                if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
                    self.advance_ascii();
                } else {
                    break;
                }
            }
            if self.bytes.get(self.pos) == Some(&b'/') {
                match self.bytes.get(self.pos + 1) {
                    Some(&b'/') => {
                        let start_byte = self.pos;
                        self.advance_ascii();
                        self.advance_ascii();
                        while let Some(ch) = self.peek_char() {
                            if ch == '\n' {
                                break;
                            }
                            self.advance_char();
                        }
                        self.comments.push(start_byte..self.pos);
                        continue;
                    }
                    Some(&b'*') => {
                        let start_byte = self.pos;
                        let start_line = self.line;
                        let start_col = self.col;
                        self.advance_ascii();
                        self.advance_ascii();
                        let mut closed = false;
                        while self.pos < self.bytes.len() {
                            if self.bytes.get(self.pos) == Some(&b'*')
                                && self.bytes.get(self.pos + 1) == Some(&b'/')
                            {
                                self.advance_ascii();
                                self.advance_ascii();
                                closed = true;
                                break;
                            }
                            self.advance_char();
                        }
                        if !closed {
                            return Err(self.error(
                                start_line,
                                start_col,
                                (start_byte, self.pos),
                                "unterminated block comment",
                                Some("close the comment with `*/`"),
                            ));
                        }
                        self.comments.push(start_byte..self.pos);
                        continue;
                    }
                    _ => break,
                }
            }
            break;
        }
        Ok(())
    }

    fn lex_string(&mut self, start_byte: usize, line: u32, col: u32) -> DesignResult<TokenKind> {
        self.advance_ascii();
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            match ch {
                '"' => {
                    self.advance_ascii();
                    return Ok(TokenKind::StringLit(out));
                }
                '\\' => {
                    let esc_byte = self.pos;
                    let esc_line = self.line;
                    let esc_col = self.col;
                    self.advance_ascii();
                    let Some(esc) = self.advance_char() else {
                        return Err(self.error(
                            line,
                            col,
                            (start_byte, self.pos),
                            "unterminated string literal",
                            Some("add a closing `\"`"),
                        ));
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '0' => out.push('\0'),
                        'x' => {
                            let decoded = self.lex_hex_byte_escape(esc_byte, esc_line, esc_col)?;
                            out.push(decoded);
                        }
                        'u' => {
                            let decoded = self.lex_unicode_escape(esc_byte, esc_line, esc_col)?;
                            out.push(decoded);
                        }
                        other => {
                            return Err(self.error(
                                esc_line,
                                esc_col,
                                (esc_byte, self.pos),
                                format!("invalid escape sequence `\\{other}`"),
                                Some(
                                    "supported escapes are \\\", \\\\, \\/, \\b, \\f, \\n, \\r, \\t, \\0, \\xHH, \\uHHHH, \\u{...}",
                                ),
                            ));
                        }
                    }
                }
                _ => {
                    self.advance_char();
                    out.push(ch);
                }
            }
        }
        Err(self.error(
            line,
            col,
            (start_byte, self.pos),
            "unterminated string literal",
            Some("add a closing `\"`"),
        ))
    }

    fn lex_hex_byte_escape(
        &mut self,
        esc_byte: usize,
        esc_line: u32,
        esc_col: u32,
    ) -> DesignResult<char> {
        let code = self.read_exact_hex_digits(2, esc_byte, esc_line, esc_col, "\\xHH")?;
        Ok(char::from(code as u8))
    }

    fn read_exact_hex_digits(
        &mut self,
        count: usize,
        esc_byte: usize,
        esc_line: u32,
        esc_col: u32,
        label: &str,
    ) -> DesignResult<u32> {
        let hex_start = self.pos;
        for _ in 0..count {
            match self.bytes.get(self.pos) {
                Some(&b) if b.is_ascii_hexdigit() => self.advance_ascii(),
                Some(_) => {
                    let end = self
                        .peek_char()
                        .map_or(self.pos, |ch| self.pos + ch.len_utf8());
                    return Err(self.error(
                        esc_line,
                        esc_col,
                        (esc_byte, end),
                        format!("invalid hex digit in `{label}` escape"),
                        None,
                    ));
                }
                None => {
                    return Err(self.error(
                        esc_line,
                        esc_col,
                        (esc_byte, self.pos),
                        format!("unterminated `{label}` escape"),
                        None,
                    ));
                }
            }
        }
        let hex = &self.src[hex_start..self.pos];
        u32::from_str_radix(hex, 16).map_err(|_| {
            self.error(
                esc_line,
                esc_col,
                (esc_byte, self.pos),
                format!("invalid hex value in `{label}` escape"),
                None,
            )
        })
    }

    fn lex_unicode_escape(
        &mut self,
        esc_byte: usize,
        esc_line: u32,
        esc_col: u32,
    ) -> DesignResult<char> {
        if self.bytes.get(self.pos) == Some(&b'{') {
            self.advance_ascii();
            let hex_start = self.pos;
            while let Some(&b) = self.bytes.get(self.pos) {
                if b == b'}' {
                    break;
                }
                if !b.is_ascii_hexdigit() {
                    let end = self
                        .peek_char()
                        .map_or(self.pos, |ch| self.pos + ch.len_utf8());
                    return Err(self.error(
                        esc_line,
                        esc_col,
                        (esc_byte, end),
                        "invalid hex digit in `\\u{...}` escape",
                        None,
                    ));
                }
                self.advance_ascii();
            }
            let hex_end = self.pos;
            if self.bytes.get(self.pos) != Some(&b'}') {
                return Err(self.error(
                    esc_line,
                    esc_col,
                    (esc_byte, self.pos),
                    "unterminated `\\u{...}` escape",
                    Some("close the escape with `}`"),
                ));
            }
            self.advance_ascii();
            let hex = &self.src[hex_start..hex_end];
            if hex.is_empty() || hex.len() > 6 {
                return Err(self.error(
                    esc_line,
                    esc_col,
                    (esc_byte, self.pos),
                    "unicode escape must contain 1 to 6 hex digits",
                    None,
                ));
            }
            let code = u32::from_str_radix(hex, 16).map_err(|_| {
                self.error(
                    esc_line,
                    esc_col,
                    (esc_byte, self.pos),
                    format!("invalid unicode code point `\\u{{{hex}}}`"),
                    None,
                )
            })?;
            return char::from_u32(code).ok_or_else(|| {
                self.error(
                    esc_line,
                    esc_col,
                    (esc_byte, self.pos),
                    format!("invalid unicode scalar value `\\u{{{hex}}}`"),
                    None,
                )
            });
        }

        let code = self.read_exact_hex_digits(4, esc_byte, esc_line, esc_col, "\\uHHHH")?;
        if (0xD800..=0xDBFF).contains(&code) {
            if self.bytes.get(self.pos) == Some(&b'\\')
                && self.bytes.get(self.pos + 1) == Some(&b'u')
            {
                self.advance_ascii();
                self.advance_ascii();
                let low = self.read_exact_hex_digits(4, esc_byte, esc_line, esc_col, "\\uHHHH")?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err(self.error(
                        esc_line,
                        esc_col,
                        (esc_byte, self.pos),
                        format!("expected low surrogate after high surrogate `\\u{code:04X}`"),
                        None,
                    ));
                }
                let scalar = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                return char::from_u32(scalar).ok_or_else(|| {
                    self.error(
                        esc_line,
                        esc_col,
                        (esc_byte, self.pos),
                        format!("invalid surrogate pair `\\u{code:04X}\\u{low:04X}`"),
                        None,
                    )
                });
            }
            return Err(self.error(
                esc_line,
                esc_col,
                (esc_byte, self.pos),
                format!("unpaired high surrogate `\\u{code:04X}`"),
                Some("pair high surrogates with a low surrogate `\\uDC00`..`\\uDFFF`"),
            ));
        }
        if (0xDC00..=0xDFFF).contains(&code) {
            return Err(self.error(
                esc_line,
                esc_col,
                (esc_byte, self.pos),
                format!("unpaired low surrogate `\\u{code:04X}`"),
                None,
            ));
        }
        char::from_u32(code).ok_or_else(|| {
            self.error(
                esc_line,
                esc_col,
                (esc_byte, self.pos),
                format!("invalid unicode scalar value `\\u{code:04X}`"),
                None,
            )
        })
    }

    fn lex_hex_color(&mut self, start_byte: usize, line: u32, col: u32) -> DesignResult<TokenKind> {
        self.advance_ascii();
        let digits_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_alphanumeric() {
                self.advance_ascii();
            } else {
                break;
            }
        }
        let digits = &self.src[digits_start..self.pos];
        let valid_len = matches!(digits.len(), 3 | 4 | 6 | 8);
        if !valid_len || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(self.error(
                line,
                col,
                (start_byte, self.pos),
                format!("invalid hex color `#{digits}`"),
                Some("expected #rgb, #rgba, #rrggbb, or #rrggbbaa"),
            ));
        }
        Ok(TokenKind::HexColor(
            self.src[start_byte..self.pos].to_owned(),
        ))
    }

    fn lex_prefixed_ref(
        &mut self,
        start_byte: usize,
        line: u32,
        col: u32,
        is_token: bool,
    ) -> DesignResult<TokenKind> {
        self.advance_ascii();
        let name_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ref_char(b) {
                self.advance_ascii();
            } else {
                break;
            }
        }
        let name = &self.src[name_start..self.pos];
        if name.is_empty() || name.starts_with('.') || name.ends_with('.') {
            let label = if is_token { "token" } else { "style" };
            let sigil = if is_token { '$' } else { '@' };
            return Err(self.error(
                line,
                col,
                (start_byte, self.pos),
                format!("invalid {label} reference `{sigil}{name}`"),
                Some("expected an identifier like `bg.surface` or `alias.token`"),
            ));
        }
        if is_token && self.at_alpha_slash() {
            let name = name.to_owned();
            let alpha = self.lex_token_alpha(&name)?;
            Ok(TokenKind::FadedTokenRef { name, alpha })
        } else if is_token {
            Ok(TokenKind::TokenRef(name.to_owned()))
        } else {
            Ok(TokenKind::StyleRef(name.to_owned()))
        }
    }

    /// Whether a `/` follows that starts no comment.
    fn at_alpha_slash(&self) -> bool {
        self.bytes.get(self.pos) == Some(&b'/')
            && !matches!(self.bytes.get(self.pos + 1), Some(b'/' | b'*'))
    }

    fn lex_token_alpha(&mut self, name: &str) -> DesignResult<TokenAlpha> {
        let (slash, line, col) = (self.pos, self.line, self.col);
        self.advance_ascii();
        let start = self.pos;
        while self.peek_char().is_some_and(is_alpha_char) {
            self.advance_char();
        }
        let text = &self.src[start..self.pos];
        TokenAlpha::parse_modifier(text).map_err(|error| {
            self.error(
                line,
                col,
                (slash, self.pos),
                format!("invalid token reference `${name}/{text}`: {error}"),
                Some(&error.hint()),
            )
        })
    }

    fn lex_number(&mut self, start_byte: usize, line: u32, col: u32) -> DesignResult<TokenKind> {
        if matches!(self.bytes.get(self.pos), Some(b'-' | b'+')) {
            self.advance_ascii();
        }
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.advance_ascii();
        }
        if self.bytes.get(self.pos) == Some(&b'.')
            && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit)
        {
            self.advance_ascii();
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.advance_ascii();
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            let exp_offset = if matches!(self.bytes.get(self.pos + 1), Some(b'+' | b'-')) {
                2
            } else {
                1
            };
            if self
                .bytes
                .get(self.pos + exp_offset)
                .is_some_and(u8::is_ascii_digit)
            {
                for _ in 0..exp_offset {
                    self.advance_ascii();
                }
                while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.advance_ascii();
                }
            }
        }
        let raw = &self.src[start_byte..self.pos];
        let value = raw.parse::<f64>().map_err(|_| {
            self.error(
                line,
                col,
                (start_byte, self.pos),
                format!("invalid numeric literal `{raw}`"),
                None,
            )
        })?;
        if !value.is_finite() {
            return Err(self.error(
                line,
                col,
                (start_byte, self.pos),
                format!("non-finite numeric literal `{raw}`"),
                Some("numbers must be finite IEEE-754 values"),
            ));
        }
        Ok(TokenKind::Number(value))
    }

    fn lex_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ident_continue(b) {
                self.advance_ascii();
            } else {
                break;
            }
        }
        TokenKind::Ident(self.src[start..self.pos].to_owned())
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn advance_ascii(&mut self) {
        let b = self.bytes[self.pos];
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else if b != b'\r' {
            self.col += 1;
        }
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else if ch != '\r' {
            self.col += 1;
        }
        Some(ch)
    }

    fn error(
        &self,
        line: u32,
        col: u32,
        span: (usize, usize),
        message: impl Into<String>,
        hint: Option<&str>,
    ) -> DesignError {
        DesignError::Parse(Box::new(ParseDiagnostic {
            file: self.file.clone(),
            line,
            col,
            span,
            message: message.into(),
            hint: hint.map(ToOwned::to_owned),
        }))
    }
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
}

fn is_ref_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
}

/// Runs up to the next delimiter, so that an error shows the whole of a bad alpha.
fn is_alpha_char(c: char) -> bool {
    !c.is_whitespace() && !"/,:=()[]{}\"$@#".contains(c)
}
