//! Binds each comment of a source to a statement of the printed text.

use std::ops::Range;

use crate::lang::parser::syntax::StatementKind;

use super::tree::{Names, StatementTree};
use super::{comment_text, is_line_comment};

#[derive(Debug, Clone, Copy)]
pub(super) struct Comment<'a> {
    pub(super) text: &'a str,
    /// An empty line stands behind it.
    pub(super) is_apart: bool,
}

impl Comment<'_> {
    /// Nothing else can follow on its line.
    fn ends_line(&self) -> bool {
        is_line_comment(self.text) || self.text.contains('\n')
    }
}

/// The comments of one statement of the printed text.
#[derive(Debug, Default)]
pub(super) struct Attached<'a> {
    pub(super) above: Vec<Comment<'a>>,
    /// On the line of its `{`.
    pub(super) opening: Vec<Comment<'a>>,
    /// Behind the last statement of its block.
    pub(super) inside: Vec<Comment<'a>>,
    /// On its last line.
    pub(super) behind: Vec<Comment<'a>>,
}

#[derive(Debug)]
pub(super) struct Placed<'a> {
    pub(super) file_start: Vec<Comment<'a>>,
    pub(super) file_end: Vec<Comment<'a>>,
    pub(super) statements: Vec<Attached<'a>>,
}

/// A printed text that comments of the source can go to.
pub(super) struct Target<'a> {
    pub(super) tree: &'a StatementTree,
    pub(super) names: Names<'a>,
}

/// A place at a statement of the source.
#[derive(Debug, Clone, Copy)]
pub(super) enum Place {
    FileStart,
    Above(usize),
    Header(usize),
    Opening(usize),
    /// At the end of a block, or of the file.
    Inside(Option<usize>),
    Behind(usize),
}

impl Place {
    pub(super) fn statement(self) -> Option<usize> {
        match self {
            Self::FileStart | Self::Inside(None) => None,
            Self::Above(own)
            | Self::Header(own)
            | Self::Opening(own)
            | Self::Behind(own)
            | Self::Inside(Some(own)) => Some(own),
        }
    }
}

/// Puts each comment in the one of `targets` that `target_of` says.
///
/// Fails with the place of a comment whose own statement is not in the printed text any more.
pub(super) fn place_comments<'a>(
    source: &'a str,
    spans: &[Range<usize>],
    from: &StatementTree,
    targets: &[Target<'_>],
    target_of: impl Fn(Place) -> usize,
) -> Result<Vec<Placed<'a>>, usize> {
    let find = |target: &Target<'_>| from.find_in(target.tree, target.names);
    let found: Vec<_> = targets.iter().map(find).collect();
    let replaced = from.replaced();
    let mut placed: Vec<_> = targets.iter().map(|to| Placed::new(to.tree)).collect();
    let head_end = file_head_end(source, spans, from);
    for (idx, span) in spans.iter().enumerate() {
        let next = spans.get(idx + 1).map(|next| next.start);
        let comment = Comment {
            text: comment_text(&source[span.clone()]),
            is_apart: is_apart(source, span.end, next),
        };
        let place = if span.end <= head_end {
            Place::FileStart
        } else {
            place_of(source, span, from)
        };
        let target = target_of(place);
        let found = &found[target];
        if let Some(own) = place.statement()
            && (replaced[own]
                || from.statements[own].kind == StatementKind::Preservation && found[own].is_none())
        {
            return Err(span.start);
        }
        placed[target].add(place, comment, from, found);
    }
    for (to, placed) in targets.iter().zip(&mut placed) {
        for (idx, own) in placed.statements.iter_mut().enumerate() {
            own.settle(to.tree, idx);
        }
    }
    Ok(placed)
}

/// Whether an empty line stands between `end` and the next word or comment.
fn is_apart(source: &str, end: usize, next_comment: Option<usize>) -> bool {
    let rest = &source[end..next_comment.unwrap_or(source.len())];
    let gap = rest.len() - rest.trim_start().len();
    rest[..gap].matches('\n').count() > 1
}

/// The end of the comments that speak of the file: those that an empty line parts from the rest.
fn file_head_end(source: &str, spans: &[Range<usize>], from: &StatementTree) -> usize {
    let Some(&first) = from.children(None).first() else {
        return source.len();
    };
    let first = from.statements[first].span.start;
    let head = spans.partition_point(|span| span.start < first);
    (0..head)
        .rev()
        .find(|&idx| {
            let next = spans.get(idx + 1).map(|next| next.start);
            is_apart(source, spans[idx].end, next)
        })
        .map_or(0, |idx| spans[idx].end)
}

fn place_of(source: &str, span: &Range<usize>, from: &StatementTree) -> Place {
    let same_line = |from: usize, to: usize| !source[from..to].contains('\n');
    let parent = from.at(span.start);
    let block = parent.map(|idx| from.statements[idx].block.clone());
    let brace = match (parent, block) {
        (Some(_), Some(Some(block))) if span.start > block.start && span.start < block.end => {
            Some(block.start + 1)
        }
        (Some(idx), _) => return Place::Header(idx),
        (None, _) => None,
    };
    let siblings = from.children(parent);
    let after = siblings.partition_point(|&idx| from.statements[idx].span.start < span.start);
    let previous = after.checked_sub(1).map(|idx| siblings[idx]);
    let next = siblings.get(after).copied();
    if let Some(previous) = previous
        && same_line(from.statements[previous].span.end, span.start)
    {
        return Place::Behind(previous);
    }
    let Some(next) = next else {
        return Place::Inside(parent);
    };
    if let (None, Some(parent), Some(brace)) = (previous, parent, brace)
        && same_line(brace, span.start)
        && !same_line(span.end, from.statements[next].span.start)
    {
        return Place::Opening(parent);
    }
    Place::Above(next)
}

/// Whether a comment at a statement that is not printed can stay in the block around it.
fn is_list(kind: StatementKind) -> bool {
    matches!(
        kind,
        StatementKind::Design
            | StatementKind::Collection
            | StatementKind::Styles
            | StatementKind::CodeConnect
            | StatementKind::Page
            | StatementKind::InternalComponents
            | StatementKind::Slot
    )
}

impl<'a> Placed<'a> {
    fn new(to: &StatementTree) -> Self {
        Self {
            file_start: Vec::new(),
            file_end: Vec::new(),
            statements: to.statements.iter().map(|_| Attached::default()).collect(),
        }
    }

    fn add(
        &mut self,
        place: Place,
        comment: Comment<'a>,
        from: &StatementTree,
        found: &[Option<usize>],
    ) {
        let joined = Comment {
            is_apart: false,
            ..comment
        };
        let Some(own) = place.statement() else {
            return match place {
                Place::FileStart => self.file_start.push(comment),
                _ => self.file_end.push(comment),
            };
        };
        let Some(to) = found[own] else {
            return self.add_near(own, joined, from, found);
        };
        let to = &mut self.statements[to];
        match place {
            Place::Header(_) => to.above.push(joined),
            Place::Opening(_) => to.opening.push(joined),
            Place::Inside(_) => to.inside.push(comment),
            Place::Behind(_) => to.behind.push(joined),
            _ => to.above.push(comment),
        }
    }

    /// `own` is not printed: a line of a node became part of its header, or a block was empty.
    fn add_near(
        &mut self,
        mut own: usize,
        comment: Comment<'a>,
        from: &StatementTree,
        found: &[Option<usize>],
    ) {
        loop {
            let parent = from.statements[own].parent;
            if parent.is_none_or(|idx| is_list(from.statements[idx].kind)) {
                let siblings = from.children(parent);
                let next = siblings
                    .iter()
                    .filter(|&&idx| idx > own)
                    .find_map(|&idx| found[idx]);
                if let Some(next) = next {
                    return self.statements[next].above.push(comment);
                }
                match parent {
                    None => return self.file_end.push(comment),
                    Some(idx) => {
                        if let Some(to) = found[idx] {
                            return self.statements[to].inside.push(comment);
                        }
                        own = idx;
                    }
                }
            } else if let Some(idx) = parent {
                if let Some(to) = found[idx] {
                    return self.statements[to].above.push(comment);
                }
                own = idx;
            }
        }
    }
}

impl Attached<'_> {
    /// Moves what the printed statement has no room for to where a second run would find it.
    fn settle(&mut self, to: &StatementTree, idx: usize) {
        let statement = &to.statements[idx];
        let has_lines = !to.children(Some(idx)).is_empty();
        if statement.block.is_none() && !can_have_block(statement.kind) {
            self.above.append(&mut self.inside);
        }
        if !has_lines {
            // Without statements there is no line of a `{` to stay on.
            let into = if self.inside.is_empty() {
                &mut self.behind
            } else {
                &mut self.inside
            };
            into.splice(0..0, self.opening.drain(..));
        }
        for line in [&mut self.opening, &mut self.behind] {
            let full = line.iter().position(Comment::ends_line);
            let room = full.map_or(line.len(), |last| last + 1);
            self.above.extend(line.drain(room..));
        }
    }
}

/// Whether `{ }` behind a statement printed without a block leaves its meaning alone.
fn can_have_block(kind: StatementKind) -> bool {
    matches!(
        kind,
        StatementKind::Node
            | StatementKind::Page
            | StatementKind::Slot
            | StatementKind::Style
            | StatementKind::CodeConnect
    )
}
