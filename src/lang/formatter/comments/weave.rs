//! Writes placed comments into the printed text.

use super::placement::{Comment, Placed};
use super::tree::StatementTree;

const INDENT: &str = "  ";

pub(super) fn weave(printed: &str, to: &StatementTree, placed: Placed<'_>) -> String {
    let mut inserts: Vec<(usize, String)> = Vec::new();
    for (statement, own) in to.statements.iter().zip(&placed.statements) {
        let (start, end) = (statement.span.start, statement.span.end);
        let line = line_start(printed, start);
        let indent = &printed[line..start];
        let deeper = format!("{indent}{INDENT}");
        if !own.above.is_empty() {
            inserts.push((line, lines(&own.above, indent, true)));
        }
        if let Some(block) = &statement.block
            && !own.opening.is_empty()
        {
            inserts.push((block.start + 1, same_line(&own.opening)));
        }
        if !own.inside.is_empty() {
            let text = lines(&own.inside, &deeper, false);
            inserts.push(match &statement.block {
                None => (end, format!(" {{\n{text}{indent}}}")),
                Some(block) if block.end == block.start + 2 => {
                    (block.start + 1, format!("\n{text}{indent}"))
                }
                Some(block) => (line_start(printed, block.end - 1), text),
            });
        }
        if !own.behind.is_empty() {
            inserts.push((end, same_line(&own.behind)));
        }
    }
    // Stable, so what goes to the same place keeps the order from above.
    inserts.sort_by_key(|(at, _)| *at);

    let mut out = lines(&placed.file_start, "", !printed.is_empty());
    let mut done = 0;
    for (at, text) in inserts {
        out.push_str(&printed[done..at]);
        out.push_str(&text);
        done = at;
    }
    out.push_str(&printed[done..]);
    out.push_str(&lines(&placed.file_end, "", false));
    out
}

fn line_start(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |at| at + 1)
}

/// One comment per line; an empty line at the end only if a statement follows.
fn lines(comments: &[Comment<'_>], indent: &str, is_followed: bool) -> String {
    let mut out = String::new();
    for (idx, comment) in comments.iter().enumerate() {
        out.push_str(indent);
        out.push_str(comment.text);
        out.push('\n');
        if comment.is_apart && (is_followed || idx + 1 < comments.len()) {
            out.push('\n');
        }
    }
    out
}

fn same_line(comments: &[Comment<'_>]) -> String {
    comments
        .iter()
        .flat_map(|comment| [" ", comment.text])
        .collect()
}
