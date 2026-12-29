use akort_design::docs_embed::{DocsResponse, lookup};
use akort_design::error::DesignResult;

use crate::args::{ParsedCmd, print_json};

pub(crate) fn run_docs(cmd: &ParsedCmd) -> DesignResult<u8> {
    let found = lookup(&cmd.pos, cmd.opt("--search"))?;
    let is_empty = matches!(&found, DocsResponse::Search { hits, .. } if hits.is_empty());
    if cmd.json {
        print_json(&found)?;
    } else if is_empty {
        eprint!("note: {}", found.to_text());
    } else {
        print!("{}", found.to_text());
    }
    Ok(0)
}
