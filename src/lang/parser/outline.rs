//! Records which statements a module has and where they lie, for [`super::syntax::ModuleSyntax`].

use super::Parser;
use super::syntax::{StatementKind, StatementSyntax};

impl Parser<'_> {
    /// The next word begins a statement of `kind`. Ends with [`Self::close_statement`].
    pub(super) fn open_statement(&mut self, kind: StatementKind) {
        let start = self.peek().start_byte;
        let Some(syntax) = &mut self.syntax else {
            return;
        };
        let parent = self.open_statements.last().copied();
        self.open_statements.push(syntax.statements.len());
        syntax.statements.push(StatementSyntax {
            kind,
            name: String::new(),
            mode: None,
            parent,
            span: start..start,
            block: None,
        });
    }

    fn open_statement_mut(&mut self) -> Option<&mut StatementSyntax> {
        let idx = *self.open_statements.last()?;
        self.syntax.as_mut()?.statements.get_mut(idx)
    }

    /// Says what tells the open statement apart from its siblings of the same kind.
    pub(super) fn name_statement(&mut self, name: &str) {
        if let Some(statement) = self.open_statement_mut() {
            name.clone_into(&mut statement.name);
        }
    }

    /// As [`Self::name_statement`], for the `index`th of the statements that begin with `word`.
    pub(super) fn number_statement(&mut self, word: &str, index: usize) {
        if let Some(statement) = self.open_statement_mut() {
            statement.name = format!("{word} {index}");
        }
    }

    pub(super) fn set_statement_mode(&mut self, mode: &str) {
        if let Some(statement) = self.open_statement_mut() {
            statement.mode = Some(mode.to_owned());
        }
    }

    /// The next word is the `{` of the open statement.
    pub(super) fn open_statement_block(&mut self) {
        let start = self.peek().start_byte;
        if let Some(statement) = self.open_statement_mut() {
            statement.block = Some(start..start);
        }
    }

    /// The last word read is the `}` of the open statement.
    pub(super) fn close_statement_block(&mut self) {
        let end = self.prev_end_byte();
        if let Some(block) = self
            .open_statement_mut()
            .and_then(|statement| statement.block.as_mut())
        {
            block.end = end;
        }
    }

    pub(super) fn close_statement(&mut self) {
        let end = self.prev_end_byte();
        if let Some(statement) = self.open_statement_mut() {
            statement.span.end = end;
        }
        self.open_statements.pop();
    }
}
