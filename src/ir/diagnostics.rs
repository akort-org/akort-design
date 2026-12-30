//! Lists of diagnostics without duplicates, and their short form for people and agents.

use std::collections::HashMap;
use std::collections::hash_map::{Entry, RandomState};
use std::hash::BuildHasher;

use super::{CapabilityDiagnostic, IMPORT_DIAGNOSTIC_MAX_SAMPLES};

/// Messages that a summary keeps per code; the rest are only counted.
const MAX_MESSAGES: usize = 3;

/// Finds the diagnostics of one list, which the caller keeps, by their hash.
#[derive(Debug, Default)]
pub struct DiagnosticIndex {
    hasher: RandomState,
    positions: HashMap<u64, usize>,
}

impl DiagnosticIndex {
    /// Bytes that an index of `count` diagnostics holds at most.
    pub fn heap_bytes(count: usize) -> usize {
        // At most 7 of 8 slots are full, their number is a power of two, and each has a control byte, as have 16 more.
        let slots = (count.saturating_mul(8) / 7 + 1).next_power_of_two().max(4);
        slots
            .saturating_mul(size_of::<(u64, usize)>() + 1)
            .saturating_add(16)
    }

    /// Whether `list` lacks `diag`, which the caller then adds at its end.
    pub fn insert(&mut self, list: &[CapabilityDiagnostic], diag: &CapabilityDiagnostic) -> bool {
        match self.positions.entry(self.hasher.hash_one(diag)) {
            Entry::Vacant(slot) => {
                slot.insert(list.len());
                true
            }
            // Two different diagnostics with one hash are told apart by the list itself.
            Entry::Occupied(slot) => list.get(*slot.get()) != Some(diag) && !list.contains(diag),
        }
    }
}

/// Diagnostics in the order they came, each once.
#[derive(Debug, Default)]
pub struct DiagnosticList {
    entries: Vec<CapabilityDiagnostic>,
    index: DiagnosticIndex,
}

impl DiagnosticList {
    pub fn push(&mut self, diag: CapabilityDiagnostic) {
        if self.index.insert(&self.entries, &diag) {
            self.entries.push(diag);
        }
    }

    pub fn into_vec(self) -> Vec<CapabilityDiagnostic> {
        self.entries
    }
}

impl Extend<CapabilityDiagnostic> for DiagnosticList {
    fn extend<I: IntoIterator<Item = CapabilityDiagnostic>>(&mut self, diagnostics: I) {
        for diag in diagnostics {
            self.push(diag);
        }
    }
}

/// A page background that a compiled `.fig` holds as a plain color.
pub(crate) const PAGE_BACKGROUND_TOKEN_NOT_EXPORTED: &str = "PageBackgroundTokenNotExported";

/// Codes about what a `.fig` cannot hold although every view of the design shows it right.
const FILE_ONLY_CODES: [&str; 1] = [PAGE_BACKGROUND_TOKEN_NOT_EXPORTED];

/// What a compile reports to a view, for which the `.fig` is only a step on the way.
pub(crate) fn without_file_only(
    mut diagnostics: Vec<CapabilityDiagnostic>,
) -> Vec<CapabilityDiagnostic> {
    diagnostics.retain(|diag| !FILE_ONLY_CODES.contains(&diag.code.as_str()));
    diagnostics
}

/// Adds what `list` does not hold yet, in time that grows with both lengths and not with their product.
pub fn extend_diagnostics_dedup(
    list: &mut Vec<CapabilityDiagnostic>,
    added: impl IntoIterator<Item = CapabilityDiagnostic>,
) {
    let mut added = added.into_iter().peekable();
    if added.peek().is_none() {
        return;
    }
    let mut all = DiagnosticList::default();
    all.extend(std::mem::take(list));
    all.extend(added);
    *list = all.into_vec();
}

/// The message of `count` equal diagnostics, some of them on `nodes`.
pub(super) fn grouped_message(message: &str, count: u64, nodes: &str) -> String {
    let noun = if count == 1 {
        "occurrence"
    } else {
        "occurrences"
    };
    if nodes.is_empty() {
        format!("{message} ({count} {noun})")
    } else {
        format!("{message} ({count} {noun}; sample nodes: {nodes})")
    }
}

/// The diagnostics that share a code and a message.
struct Group<'a> {
    message: &'a str,
    first: &'a CapabilityDiagnostic,
    count: usize,
    nodes: Vec<&'a str>,
}

impl<'a> Group<'a> {
    fn new(message: &'a str, first: &'a CapabilityDiagnostic) -> Self {
        Self {
            message,
            first,
            count: 0,
            nodes: Vec::new(),
        }
    }

    fn add(&mut self, diag: &'a CapabilityDiagnostic) {
        self.count += 1;
        if let Some(node) = diag.node_id.as_deref()
            && self.nodes.len() < IMPORT_DIAGNOSTIC_MAX_SAMPLES
            && !self.nodes.contains(&node)
        {
            self.nodes.push(node);
        }
    }

    fn summary(&self) -> CapabilityDiagnostic {
        if self.count == 1 && self.message == self.first.message {
            return self.first.clone();
        }
        CapabilityDiagnostic {
            message: grouped_message(self.message, self.count as u64, &self.nodes.join(", ")),
            ..self.first.clone()
        }
    }
}

/// One entry per code and message, with a count and the first nodes, and one for the messages beyond the first few of a code.
pub fn summarize_diagnostics(diagnostics: &[CapabilityDiagnostic]) -> Vec<CapabilityDiagnostic> {
    let mut by_code: Vec<Vec<Group<'_>>> = Vec::new();
    let mut codes: HashMap<&str, usize> = HashMap::new();
    for diag in diagnostics {
        let at = *codes.entry(&diag.code).or_insert_with(|| {
            by_code.push(Vec::new());
            by_code.len() - 1
        });
        let groups = &mut by_code[at];
        let mut named = groups.iter().take(MAX_MESSAGES);
        let known = named.position(|group| group.message == diag.message);
        let at = known.unwrap_or(groups.len().min(MAX_MESSAGES));
        if at == groups.len() {
            let message = if at < MAX_MESSAGES {
                diag.message.as_str()
            } else {
                "other messages of this code"
            };
            groups.push(Group::new(message, diag));
        }
        groups[at].add(diag);
    }
    by_code.iter().flatten().map(Group::summary).collect()
}

impl CapabilityDiagnostic {
    /// `[code] node: message`, as reports list them.
    pub fn to_line(&self) -> String {
        match &self.node_id {
            Some(node) => format!("[{}] {node}: {}", self.code, self.message),
            None => format!("[{}] {}", self.code, self.message),
        }
    }

    /// Reads what [`Self::to_line`] wrote. A message that starts with a word and a colon may count as a node, but gives the same line again.
    pub fn from_line(line: &str) -> Option<Self> {
        let (code, rest) = line.strip_prefix('[')?.split_once("] ")?;
        let is_node = |id: &str| !id.is_empty() && !id.contains(char::is_whitespace);
        let (node_id, message) = match rest.split_once(": ").filter(|(id, _)| is_node(id)) {
            Some((id, message)) => (Some(id.to_owned()), message),
            None => (None, rest),
        };
        Some(Self {
            code: code.to_owned(),
            node_id,
            message: message.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(code: &str, node: Option<&str>, message: &str) -> CapabilityDiagnostic {
        CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: node.map(str::to_owned),
            message: message.to_owned(),
        }
    }

    fn numbered(code: &str, count: usize) -> Vec<CapabilityDiagnostic> {
        (0..count)
            .map(|at| diag(code, Some(&format!("1:{at}")), "is approximated"))
            .collect()
    }

    #[test]
    fn a_list_keeps_the_first_of_equal_entries_in_order() {
        let kept = [
            diag("A", Some("1"), "x"),
            diag("A", Some("2"), "x"),
            diag("A", None, "x"),
            diag("B", Some("1"), "x"),
            diag("A", Some("1"), "y"),
        ];
        let mut list = vec![kept[0].clone(), kept[1].clone()];
        let added = [1, 2, 0, 3, 2, 4, 3].map(|at: usize| kept[at].clone());
        extend_diagnostics_dedup(&mut list, added);
        assert_eq!(list, kept);
    }

    #[test]
    fn a_shared_hash_hides_no_diagnostic() {
        let (a, b) = (diag("A", None, "x"), diag("B", None, "x"));
        let mut index = DiagnosticIndex::default();
        let hash = index.hasher.hash_one(&b);
        index.positions.insert(hash, 0);
        let list = [a, b.clone()];
        assert!(index.insert(&list[..1], &b));
        assert!(!index.insert(&list, &b));
    }

    #[test]
    fn the_size_of_an_index_covers_its_table() {
        for count in [0, 1, 3, 4, 7, 8, 14, 15, 28, 29, 1000] {
            let mut positions: HashMap<u64, usize> = HashMap::new();
            positions.extend((0..count).map(|at| (at as u64, at)));
            let held = positions.capacity() * (size_of::<(u64, usize)>() + 1);
            assert!(DiagnosticIndex::heap_bytes(count) >= held, "{count}");
        }
    }

    #[test]
    fn a_summary_names_the_first_nodes_and_counts_the_rest() {
        let mut found = numbered("Blur", 20_000);
        found.insert(1, diag("Font", None, "fallback"));
        assert_eq!(
            summarize_diagnostics(&found),
            [
                diag(
                    "Blur",
                    Some("1:0"),
                    "is approximated (20000 occurrences; sample nodes: 1:0, 1:1, 1:2, 1:3, 1:4, 1:5, 1:6, 1:7)"
                ),
                diag("Font", None, "fallback"),
            ]
        );
        let two = summarize_diagnostics(&numbered("Blur", 2));
        assert_eq!(
            two[0].message,
            "is approximated (2 occurrences; sample nodes: 1:0, 1:1)"
        );
        let one = numbered("Blur", 1);
        assert_eq!(summarize_diagnostics(&one), one);
    }

    #[test]
    fn a_summary_counts_the_messages_it_leaves_out() {
        let found: Vec<_> = (0..10)
            .map(|at| diag("Image", Some(&format!("n{at}")), &format!("no image {at}")))
            .collect();
        let summary = summarize_diagnostics(&found);
        assert_eq!(summary[..3], found[..3]);
        let rest =
            "other messages of this code (7 occurrences; sample nodes: n3, n4, n5, n6, n7, n8, n9)";
        assert_eq!(summary[3..], [diag("Image", Some("n3"), rest)]);
        let one_more = &summarize_diagnostics(&found[..4])[3];
        assert_eq!(
            one_more.message,
            "other messages of this code (1 occurrence; sample nodes: n3)"
        );
    }

    #[test]
    fn a_line_reads_back_as_the_same_line() {
        let found = [
            diag("A", Some("1:2;3:4"), "text: with a colon"),
            diag("A", None, "the shadow is drawn from its path: turned"),
            diag("A", None, "plain"),
        ];
        for diag in &found {
            assert_eq!(
                CapabilityDiagnostic::from_line(&diag.to_line()).as_ref(),
                Some(diag)
            );
        }
        let ambiguous = diag("A", None, "limit: 3").to_line();
        let read = CapabilityDiagnostic::from_line(&ambiguous).unwrap();
        assert_eq!(read.to_line(), ambiguous);
        assert_eq!(CapabilityDiagnostic::from_line("12% differ"), None);
    }
}
