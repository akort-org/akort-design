//! Random sources from the grammar with one random edit each, from a fixed seed.

use std::collections::BTreeMap;

use akort_design::edit::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_to_document,
    patch_source,
};
use akort_design::ir::{AkDesignDocument, ColorRgba, NodeId, ParseMode, VariableValue};
use akort_design::lang::parse_source_with_limits;
use akort_design::limits::DesignLimits;

const SOURCES: usize = 12_000;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

#[derive(Clone, Copy)]
enum Gaps {
    /// Nothing where the words stay apart without it.
    Tight,
    Spaces,
    Lines,
    /// Any of the above and comments, also inside values.
    Wild,
}

#[derive(Clone, Copy)]
enum Eol {
    Lf,
    CrLf,
    Mixed,
}

struct Source {
    rng: Rng,
    words: Vec<String>,
    nodes: Vec<(String, &'static str)>,
}

impl Source {
    fn put(&mut self, words: &[&str]) {
        self.words
            .extend(words.iter().map(|word| (*word).to_owned()));
    }

    fn number(&mut self) -> &'static str {
        self.rng
            .pick(&["10", "0.5", "7.25", "1e2", "-3", "+4", "0"])
    }

    fn hex(&mut self) -> &'static str {
        self.rng
            .pick(&["#f00", "#00ff00", "#123456", "#abcdef80", "#1e1"])
    }

    fn color(&mut self) {
        if self.rng.one_in(3) {
            let red = self.rng.pick(&["1", "0", "0.25"]);
            self.put(&["rgba", "(", red, ",", "0", ",", "0.5", ",", "1", ")"]);
        } else {
            let hex = self.hex();
            self.put(&[hex]);
        }
    }

    fn color_or_token(&mut self) {
        if self.rng.one_in(3) {
            let token = self.rng.pick(&["$a", "$b", "$P.a"]);
            self.put(&[token]);
        } else {
            self.color();
        }
    }

    fn tokens(&mut self) {
        self.put(&["tokens", "P"]);
        let modes = self.rng.below(3);
        if modes > 0 {
            self.put(&["modes", "=", "[", "light", ",", "dark", "]"]);
        }
        if modes > 1 {
            self.put(&["default", "=", "dark"]);
        }
        self.put(&["{"]);
        for name in ["a", "b", "\"c d\""] {
            self.put(&["color", name]);
            let bare = !self.rng.one_in(5);
            if bare {
                self.put(&["="]);
                self.token_value();
            }
            for _ in 0..self.rng.below(3) + usize::from(!bare) {
                match self.rng.below(6) {
                    0 => self.put(&["description", "=", "\"text\""]),
                    1 => self.put(&["scopes", "=", "[", "]"]),
                    n => {
                        let mode = ["dark", "light", "\"high contrast\"", "wide"][n - 2];
                        self.put(&[mode, "="]);
                        self.token_value();
                    }
                }
            }
        }
        if self.rng.one_in(2) {
            let gap = self.number();
            self.put(&["float", "gap", "=", gap]);
        }
        self.put(&["}"]);
        if self.rng.one_in(4) {
            self.put(&[
                "tokens", "P", "modes", "=", "[", "dark", "]", "{", "color", "e", "=",
            ]);
            self.token_value();
            self.put(&["}"]);
        }
        if self.rng.one_in(4) {
            let name = self.rng.pick(&["dark", "contrast"]);
            self.put(&["theme-override", "P", "mode", "=", name, "{", "a", "="]);
            self.token_value();
            self.put(&["}"]);
        }
    }

    fn token_value(&mut self) {
        match self.rng.below(5) {
            0 => self.put(&["$b"]),
            1 => self.put(&["alias", "(", "\"P\"", ",", "\"a\"", ")"]),
            _ => self.color(),
        }
    }

    fn header_attr(&mut self, kind: &str) {
        let is_text = kind == "text";
        match self.rng.below(18) {
            0 | 1 => {
                let key = self.rng.pick(&["x", "y"]);
                let value = self.number();
                self.put(&[key, "=", value]);
            }
            2..=4 => {
                let key = self
                    .rng
                    .pick(&["w", "h", "width", "height", "size", "size"]);
                let value = self.rng.pick(&["10", "0.5", "1e2", "20", "33"]);
                self.put(&[key, "=", value]);
            }
            5 if self.rng.one_in(3) => {
                let key = self.rng.pick(&["w", "h"]);
                let value = self.rng.pick(&["fill", "hug", "$gap"]);
                self.put(&[key, "=", value]);
            }
            6..=10 => {
                if is_text && self.rng.one_in(3) {
                    self.put(&["fill", "=", "none"]);
                } else if self.rng.one_in(10) {
                    self.put(&["fill", "=", "@surface"]);
                } else {
                    let key = self.rng.pick(&["fill", "fill", "fill", "color"]);
                    self.put(&[key, "="]);
                    self.color_or_token();
                }
            }
            11 => {
                let value = self.rng.pick(&["0.5", "1", "0", "1e-1", "$gap"]);
                self.put(&["opacity", "=", value]);
            }
            12 if is_text => self.put(&["content", "=", "\"two\\nlines\""]),
            13 if is_text => {
                let entry = self.rng.pick(&["ordered", "unordered"]);
                self.put(&["list", "=", "[", entry, "2", "]"]);
            }
            14 if self.rng.one_in(6) => {
                let key = self.rng.pick(&["transform", "matrix"]);
                self.put(&[
                    key, "=", "[", "1", ",", "0", ",", "0", ",", "0", ",", "1", ",", "0", "]",
                ]);
            }
            15 => {
                self.put(&["stroke", "="]);
                self.color();
            }
            16 => self.put(&["visible", "=", "true"]),
            _ => self.put(&["name", "=", "\"a { b // c\""]),
        }
    }

    fn paint(&mut self) {
        match self.rng.below(12) {
            0 => {
                let head = self.rng.pick(&["linear", "radial"]);
                self.put(&[head, "(", "#000", "0", ",", "$a", "1", ")"]);
                return;
            }
            1 => {
                self.put(&["image", "\"hash\"", "scale", "=", "fill"]);
                return;
            }
            2..=4 => self.put(&["solid"]),
            _ => self.color_or_token(),
        }
        for _ in 0..self.rng.below(4) {
            match self.rng.below(8) {
                0..=2 => {
                    self.put(&["color", "="]);
                    self.color_or_token();
                }
                3 | 4 => {
                    let name = self.rng.pick(&["\"a\"", "\"b\""]);
                    self.put(&["token", "=", name]);
                }
                5 => {
                    let value = self.rng.pick(&["1", "0.5"]);
                    self.put(&["opacity", "=", value]);
                }
                6 => {
                    let value = self.rng.pick(&["true", "false"]);
                    self.put(&["visible", "=", value]);
                }
                _ => {
                    let value = self.rng.pick(&["normal", "multiply"]);
                    self.put(&["blend", "=", value]);
                }
            }
        }
    }

    fn override_line(&mut self) {
        let target = self.rng.pick(&["label", "\"label\"", "\"icon box\"", "bg"]);
        self.put(&["override", target]);
        match self.rng.below(12) {
            0 => self.put(&["text", "=", "\"old\""]),
            1 => self.put(&["visible", "=", "false"]),
            2 => self.put(&["opacity", "=", "0.5"]),
            3 => self.put(&["component", "=", "other"]),
            4 => self.put(&["=", "\"value\""]),
            5 => self.put(&["fill", "=", "none"]),
            6 | 7 => {
                self.put(&["fill", "="]);
                self.color_or_token();
            }
            8 => {
                self.put(&["stroke-paints", "{", "fill"]);
                self.color();
                self.put(&["}"]);
            }
            n => {
                self.put(&["{"]);
                let fills = if n == 9 { self.rng.below(3) } else { 1 };
                for _ in 0..fills {
                    self.put(&["fill"]);
                    self.paint();
                }
                self.put(&["}"]);
            }
        }
    }

    fn node(&mut self, depth: usize) {
        let kinds = [
            "rect",
            "frame",
            "frame",
            "text",
            "ellipse",
            "instance",
            "component",
        ];
        let kind = if depth == 0 {
            "artboard"
        } else {
            kinds[self.rng.below(kinds.len())]
        };
        let id = format!("n{}", self.nodes.len());
        self.nodes.push((id.clone(), kind));
        self.put(&[kind]);
        if self.rng.one_in(2) {
            self.put(&["\"Name\""]);
        }
        let attrs = self.rng.below(7);
        let id_at = self.rng.below(attrs + 1);
        for at in 0..=attrs {
            if at == id_at {
                let quoted = format!("\"{id}\"");
                self.put(&["id", "=", &quoted]);
            } else {
                self.header_attr(kind);
            }
        }
        if self.rng.one_in(3) {
            return;
        }
        self.put(&["{"]);
        for _ in 0..self.rng.below(4) {
            match self.rng.below(7) {
                0 | 1 => {
                    self.put(&["fill"]);
                    self.paint();
                }
                2 if self.rng.one_in(3) => {
                    let field = self.rng.pick(&[
                        "fill",
                        "opacity",
                        "width",
                        "size",
                        "\"fills[1]\"",
                        "stroke",
                    ]);
                    self.put(&["bind", field]);
                    if self.rng.one_in(2) {
                        self.put(&["="]);
                    }
                    self.put(&["$a"]);
                }
                3 => {
                    self.put(&["stroke"]);
                    self.color();
                }
                4 if kind == "text" && self.rng.one_in(3) => {
                    self.put(&["span", "\"part\"", "size", "=", "9"]);
                }
                _ if kind == "instance" => self.override_line(),
                _ if depth < 3 && matches!(kind, "artboard" | "frame" | "component") => {
                    self.node(depth + 1);
                }
                _ => {}
            }
        }
        self.put(&["}"]);
    }

    fn render(&mut self, gaps: Gaps, eol: Eol) -> String {
        let mut out = String::new();
        let mut comments = 0;
        for word in std::mem::take(&mut self.words) {
            let shape = match gaps {
                Gaps::Tight => 0,
                Gaps::Spaces => 1,
                Gaps::Lines => [0, 1, 1, 3][self.rng.below(4)],
                Gaps::Wild => self.rng.below(8),
            };
            match shape {
                0 => {}
                1 => out.push(' '),
                2 => out.push_str(" \t "),
                3 | 4 => {
                    self.line_break(&mut out, eol);
                    out.push_str(["", "  ", "\t"][self.rng.below(3)]);
                }
                5 | 6 if self.rng.one_in(2) => {
                    comments += 1;
                    out.push_str(&format!("/*c{comments}*/"));
                }
                7 if self.rng.one_in(2) => {
                    comments += 1;
                    out.push_str(&format!("//c{comments} {{ fill"));
                    self.line_break(&mut out, eol);
                }
                _ => out.push(' '),
            }
            let in_word = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
            // `10h` is a number and a word; `1e2` and `#fffa` are not two.
            let after_number = !word.starts_with(['e', 'E'])
                && word.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && ends_with_plain_number(&out);
            if out.ends_with(in_word) && word.starts_with(in_word) && !after_number {
                out.push(' ');
            }
            out.push_str(&word);
        }
        if self.rng.one_in(2) {
            self.line_break(&mut out, eol);
        }
        out
    }

    fn line_break(&mut self, out: &mut String, eol: Eol) {
        let crlf = match eol {
            Eol::Lf => false,
            Eol::CrLf => true,
            Eol::Mixed => self.rng.one_in(2),
        };
        out.push_str(if crlf { "\r\n" } else { "\n" });
    }

    fn fill_value(&mut self) -> FillValue {
        if self.rng.one_in(2) {
            FillValue::Token(self.rng.pick(&["blue", "a", "P.b"]).to_owned())
        } else {
            FillValue::Color(self.edit_color())
        }
    }

    fn edit_color(&mut self) -> ColorRgba {
        if self.rng.one_in(3) {
            ColorRgba::new(0.123, 0.5, 1.0, 0.77)
        } else {
            ColorRgba::from_hex("#c0ffee").expect("hex")
        }
    }

    fn op(&mut self) -> EditOp {
        let has = |wanted: &str| self.nodes.iter().any(|(_, kind)| *kind == wanted);
        let (has_instance, has_text) = (has("instance"), has("text"));
        let kind = match self.rng.below(16) {
            0..=2 if !has_instance => 15,
            3 if !has_text => 15,
            kind => kind,
        };
        let wanted = match kind {
            0..=2 => Some("instance"),
            3 => Some("text"),
            _ => None,
        };
        let fitting: Vec<&(String, &str)> = self
            .nodes
            .iter()
            .filter(|(_, own)| wanted.is_none_or(|wanted| wanted == *own))
            .collect();
        let node = match fitting.len() {
            0 => NodeId::new("n0"),
            _ if self.rng.one_in(60) => NodeId::new("absent"),
            n => NodeId::new(fitting[self.rng.below(n)].0.clone()),
        };
        match kind {
            0..=2 => EditOp::SetOverride {
                instance: node,
                target_path: self
                    .rng
                    .pick(&["label", "icon box", "bg", "new"])
                    .to_owned(),
                value: match self.rng.below(8) {
                    0 => OverrideEdit::Text("new \"text\"".to_owned()),
                    1 => OverrideEdit::Visible(true),
                    2 => OverrideEdit::Opacity(0.25),
                    3 => OverrideEdit::Component(NodeId::new("swap.id")),
                    _ => OverrideEdit::Fill(self.fill_value()),
                },
            },
            3 => EditOp::SetText {
                node,
                content: self.rng.pick(&["one", "a\nb\nc", "\"q\" \\ }"]).to_owned(),
            },
            4 | 5 => EditOp::MoveNode {
                node,
                x: -12.5,
                y: 1.0e-7,
            },
            6 | 7 => {
                let (width, height) = [(64.0, 64.0), (64.0, 32.5)][self.rng.below(2)];
                EditOp::ResizeNode {
                    node,
                    width,
                    height,
                }
            }
            8 => EditOp::SetOpacity {
                node,
                opacity: 0.75,
            },
            9 | 10 => EditOp::SetToken {
                collection: "P".to_owned(),
                name: self.rng.pick(&["a", "b", "c d", "e", "absent"]).to_owned(),
                mode: [
                    None,
                    Some("dark"),
                    Some("light"),
                    Some("wide"),
                    Some("scopes"),
                ][self.rng.below(5)]
                .map(str::to_owned),
                value: match self.rng.below(3) {
                    0 => VariableValue::Alias {
                        collection: "P".to_owned(),
                        name: "b".to_owned(),
                    },
                    1 => VariableValue::Alias {
                        collection: "P".to_owned(),
                        name: "c d".to_owned(),
                    },
                    _ => VariableValue::Color(self.edit_color()),
                },
            },
            _ => EditOp::SetFill {
                node,
                index: [0, 0, 1, 1, 2][self.rng.below(5)],
                value: self.fill_value(),
            },
        }
    }
}

fn ends_with_plain_number(text: &str) -> bool {
    let word_start = text
        .rfind(|ch: char| {
            !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '#' | '$'))
        })
        .map_or(0, |at| at + 1);
    let word = &text[word_start..];
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn generate(seed: u64) -> (String, EditOp) {
    let mut source = Source {
        rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
        words: Vec::new(),
        nodes: Vec::new(),
    };
    for _ in 0..4 {
        source.rng.below(2);
    }
    // Without the block around it, the last node ends with the file.
    let in_design = !source.rng.one_in(3);
    if in_design {
        source.put(&["design", "\"D\"", "version", "=", "1", "{"]);
    }
    source.tokens();
    source.node(0);
    if in_design {
        source.put(&["}"]);
    }
    let gaps = [Gaps::Tight, Gaps::Spaces, Gaps::Lines, Gaps::Wild][source.rng.below(4)];
    let eol = [Eol::Lf, Eol::CrLf, Eol::Mixed][source.rng.below(3)];
    let text = source.render(gaps, eol);
    let op = source.op();
    (text, op)
}

fn parse(source: &str) -> Result<AkDesignDocument, String> {
    parse_source_with_limits(
        source,
        None,
        ParseMode::LosslessImport,
        &DesignLimits::default(),
    )
    .map(|module| module.document)
    .map_err(|err| err.to_string())
}

/// The numbered comments of `source` in order, whole.
fn comments(source: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("/*c").into_iter().chain(rest.find("//c")).min() {
        let tail = &rest[at..];
        let len = if tail.starts_with("/*") {
            tail.find("*/").map_or(tail.len(), |end| end + 2)
        } else {
            tail.find('\n').unwrap_or(tail.len())
        };
        found.push(&tail[..len]);
        rest = &tail[len..];
    }
    found
}

fn without_comments(source: &str) -> String {
    let mut out = source.to_owned();
    for comment in comments(source) {
        out = out.replacen(comment, " ", 1);
    }
    out
}

fn check_changes(source: &str, text: &str, changes: &[TextChange]) {
    let mut rebuilt = source.to_owned();
    for pair in changes.windows(2) {
        assert!(pair[0].range.end <= pair[1].range.start, "{changes:?}");
    }
    for change in changes.iter().rev() {
        rebuilt.replace_range(change.range.clone(), &change.inserted);
    }
    assert_eq!(rebuilt, text);
}

/// The new document must be the old one with the edit; a header `fill=$token` also binds the first fill.
fn check_document(before: &AkDesignDocument, op: &EditOp, text: &str) {
    let mut expected = before.clone();
    apply_to_document(&mut expected, op).expect("patched, so the document takes the edit");
    let mut found = parse(text).expect("patched text parses");
    if let EditOp::SetFill {
        node,
        index: 0,
        value: FillValue::Token(token),
    } = op
    {
        let own = found.nodes.get_mut(node).expect("node");
        if own.variable_bindings.fields.get("fill") == Some(token) {
            let old = before.nodes[node].variable_bindings.fields.get("fill");
            let fields = &mut own.variable_bindings.fields;
            match old {
                Some(old) => fields.insert("fill".to_owned(), old.clone()),
                None => fields.remove("fill"),
            };
            let expected = expected.nodes.get_mut(node).expect("node");
            if let Some(old) = old {
                let fields = &mut expected.variable_bindings.fields;
                fields.insert("fill".to_owned(), old.clone());
            }
        }
    }
    expected.normalize();
    assert_eq!(found, expected);
}

/// Refusals that `apply_to_document` does not give: the edit is possible, but not in this source.
fn check_source_refusal(source: &str, op: &EditOp, reason: &EditRefusal) -> &'static str {
    match reason {
        EditRefusal::CommentInsideValue => {
            let bare = without_comments(source);
            let result = patch_source(&bare, None, std::slice::from_ref(op), &Default::default());
            assert!(
                matches!(result, Ok(SourcePatch::Patched { .. })),
                "without comments: {result:?}"
            );
            "a comment stands inside the value"
        }
        EditRefusal::PlacedByMatrix => {
            assert!(source.contains("transform") || source.contains("matrix"));
            "placed by a transform= that moves nothing"
        }
        EditRefusal::SeveralDeclarations { .. } => {
            assert!(source.contains("theme-override"));
            "token declared twice"
        }
        EditRefusal::BoundToToken { token } => {
            assert!(
                matches!(
                    op,
                    EditOp::SetFill {
                        value: FillValue::Token(_),
                        ..
                    }
                ),
                "only rebinding a fill is refused for its source"
            );
            assert!(source.contains(&format!("${token}")));
            "a bind line or a later header fill binds the fill"
        }
        EditRefusal::InvalidValue(message) => {
            let known = [
                "header fill token also binds the first fill",
                "cannot bind a non-last header fill to a token",
                "`list` of the node speaks of",
                "cannot add a new mode to a theme-override entry",
                "a value for the mode",
            ];
            known
                .into_iter()
                .find(|known| message.starts_with(known))
                .unwrap_or_else(|| panic!("unexpected {reason:?}"))
        }
        _ => panic!("unexpected {reason:?}"),
    }
}

fn check(source: &str, op: &EditOp) -> String {
    let before = parse(source).unwrap_or_else(|err| panic!("the generator is wrong: {err}"));
    let result = patch_source(source, None, std::slice::from_ref(op), &Default::default());
    let on_document = apply_to_document(&mut before.clone(), op);
    match result.expect("no error for a source that parses") {
        SourcePatch::Patched { text, changes } => {
            check_changes(source, &text, &changes);
            assert_eq!(comments(source), comments(&text));
            check_document(&before, op, &text);
            "patched".to_owned()
        }
        SourcePatch::Refused { reason, .. } => match on_document {
            Err(own) => {
                assert_eq!(own, reason);
                let kind = format!("{reason:?}");
                let kind = kind.split(['(', '{', ' ']).next().unwrap_or_default();
                format!("document: {kind}")
            }
            Ok(()) => format!("source: {}", check_source_refusal(source, op, &reason)),
        },
    }
}

#[test]
fn every_edit_of_a_generated_source_is_patched_or_rightly_refused() {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for seed in 1..=SOURCES as u64 {
        let (source, op) = generate(seed);
        match std::panic::catch_unwind(|| check(&source, &op)) {
            Ok(outcome) => *counts.entry(outcome).or_default() += 1,
            Err(_) => failures.push(format!("seed {seed}: {op:?}\n{source}")),
        }
    }
    for (outcome, count) in &counts {
        println!("{count:7} {outcome}");
    }
    assert!(
        failures.is_empty(),
        "{} of {SOURCES} failed, the shortest:\n{}",
        failures.len(),
        failures.iter().min_by_key(|text| text.len()).expect("one")
    );
    assert!(counts["patched"] > SOURCES / 2);
}
