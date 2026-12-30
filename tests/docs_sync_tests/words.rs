//! Reads the words that the parser accepts out of its source.

use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Str(String),
    Ident(String),
    Punct(String),
}

impl Tok {
    fn is(&self, text: &str) -> bool {
        matches!(self, Self::Ident(own) | Self::Punct(own) if own == text)
    }
}

/// Tokens of Rust source up to its tests, without comments and character literals.
fn lex(source: &str) -> Vec<Tok> {
    let source = source.split("#[cfg(test)]").next().unwrap_or(source);
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && at(i + 1) == '/') {
                i += 1;
            }
            i += 2;
        } else if c == '"' {
            let mut text = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                text.push(at(i));
                i += 1;
            }
            i += 1;
            toks.push(Tok::Str(text));
        } else if c == 'r' && (at(i + 1) == '"' || at(i + 1) == '#') {
            let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
            let close: String = std::iter::once('"')
                .chain(std::iter::repeat_n('#', hashes))
                .collect();
            let rest: String = chars[i + hashes + 2..].iter().collect();
            let end = rest.find(&close).expect("closed raw string");
            i += hashes + 2 + rest[..end].chars().count() + close.len();
            toks.push(Tok::Str(rest[..end].to_owned()));
        } else if c == '\'' {
            let is_char = at(i + 1) == '\\' || at(i + 2) == '\'';
            i += 1;
            if is_char {
                i += if chars[i] == '\\' { 2 } else { 1 };
                while at(i) != '\'' {
                    i += 1;
                }
                i += 1;
            }
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while at(i).is_alphanumeric() || at(i) == '_' {
                i += 1;
            }
            toks.push(Tok::Ident(chars[start..i].iter().collect()));
        } else {
            let pair: String = [c, at(i + 1)].iter().collect();
            let is_pair = matches!(pair.as_str(), "=>" | "==" | "!=" | "||" | "&&" | "->");
            i += if is_pair { 2 } else { 1 };
            let text = if is_pair { pair } else { c.to_string() };
            toks.push(Tok::Punct(text));
        }
    }
    toks
}

/// Index after the bracket that closes the one at `open`.
fn after_group(toks: &[Tok], open: usize) -> usize {
    let mut depth = 0;
    for (at, tok) in toks.iter().enumerate().skip(open) {
        if ["(", "[", "{"].iter().any(|own| tok.is(own)) {
            depth += 1;
        } else if [")", "]", "}"].iter().any(|own| tok.is(own)) {
            depth -= 1;
            if depth == 0 {
                return at + 1;
            }
        }
    }
    toks.len()
}

fn strings(toks: &[Tok]) -> Vec<&str> {
    toks.iter()
        .filter_map(|tok| match tok {
            Tok::Str(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// String literals in match arms, in `matches!` and next to `==` or `!=`.
pub(crate) fn accepted_words(source: &str) -> BTreeSet<String> {
    let toks = lex(source);
    let mut found = BTreeSet::new();
    for (at, tok) in toks.iter().enumerate() {
        if tok.is("matches") && toks.get(at + 1).is_some_and(|next| next.is("!")) {
            let inside = &toks[at + 2..after_group(&toks, at + 2)];
            found.extend(strings(inside).into_iter().map(str::to_owned));
        }
        let Tok::Str(text) = tok else { continue };
        let next = toks.get(at + 1);
        let prev = at.checked_sub(1).map(|prev| &toks[prev]);
        let is_arm = next.is_some_and(|next| ["=>", "|", "if"].iter().any(|own| next.is(own)));
        let compares = |tok: Option<&Tok>| tok.is_some_and(|tok| tok.is("==") || tok.is("!="));
        if is_arm || compares(prev) || compares(next) {
            found.insert(text.clone());
        }
    }
    found
}

/// The literal at `column` of every tuple or call in the table `name`; from the end if `column` is negative.
pub(crate) fn table_words(source: &str, name: &str, column: isize) -> BTreeSet<String> {
    let toks = lex(source);
    let start = toks.iter().position(|tok| tok.is(name));
    let start = start.unwrap_or_else(|| panic!("no table `{name}`"));
    let value = start + toks[start..].iter().position(|tok| tok.is("=")).unwrap();
    let mut found = BTreeSet::new();
    let mut at = value + 2;
    let end = after_group(&toks, value + 1);
    while at < end {
        if !toks[at].is("(") {
            at += 1;
            continue;
        }
        let close = after_group(&toks, at);
        let row = strings(&toks[at..close]);
        let wanted = match usize::try_from(column) {
            Ok(column) => row.get(column),
            Err(_) => row.last(),
        };
        found.insert((*wanted.expect("a word in every row")).to_owned());
        at = close;
    }
    found
}

/// All words of `EFFECT_WORDS` and of the field constants before it.
pub(crate) fn effect_words(source: &str) -> BTreeSet<String> {
    // What stands before a word; `_` is any one token.
    const BEFORE: [&[&str]; 5] = [
        &["word", ":"],
        &["variant", ":", "Some", "("],
        &["field", "(", "_", ","],
        &["optional", "(", "_", ","],
        &["END_RADIUS", ":", "&", "str", "="],
    ];
    let toks = lex(source);
    let mut found = BTreeSet::new();
    for at in 0..toks.len() {
        for before in BEFORE {
            let own = toks[at..].iter().zip(before);
            let is_before = own.fold(true, |all, (tok, text)| {
                all && (*text == "_" || tok.is(text))
            });
            if is_before && let Some(Tok::Str(word)) = toks.get(at + before.len()) {
                found.insert(word.clone());
            }
        }
    }
    found
}

/// Names of the public fields of `struct name`.
pub(crate) fn struct_fields(source: &str, name: &str) -> BTreeSet<String> {
    let toks = lex(source);
    let at = toks
        .windows(2)
        .position(|pair| pair[0].is("struct") && pair[1].is(name));
    let open = at.unwrap_or_else(|| panic!("no struct `{name}`")) + 2;
    let body = &toks[open..after_group(&toks, open)];
    let fields = body
        .windows(3)
        .filter(|own| own[0].is("pub") && own[2].is(":"));
    fields
        .filter_map(|own| match &own[1] {
            Tok::Ident(field) => Some(field.clone()),
            _ => None,
        })
        .collect()
}

/// Whether `code` has `word` between characters that cannot be part of a word.
pub(crate) fn has_word(code: &str, word: &str) -> bool {
    let is_part = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    code.match_indices(word).any(|(at, _)| {
        !code[..at].chars().next_back().is_some_and(is_part)
            && !code[at + word.len()..].chars().next().is_some_and(is_part)
    })
}

#[test]
fn the_reader_finds_arms_alternatives_guards_and_comparisons() {
    let source = r##"
        match key { // "comment" =>
            "a" => x("not-this"),
            "b" | "c" => y('"'),
            "d" if free => z(r#"nor " this"#),
            _ if matches!(&tok, Kind::Ident(s) if s == "e") => {}
            other => if other != "f" { panic!("nor {other}") }
        }
        matches!(key, "g" | "h");
        #[cfg(test)]
        mod tests { matches!(key, "i") }
    "##;
    let found: Vec<_> = accepted_words(source).into_iter().collect();
    assert_eq!(found, ["a", "b", "c", "d", "e", "f", "g", "h"]);
}

#[test]
fn a_word_is_found_only_as_a_whole() {
    assert!(has_word("rect w=20", "w"));
    assert!(has_word("a|w", "w"));
    assert!(!has_word("width=20 min-w=3 w_x", "w"));
}
