use crate::error::DesignResult;
use crate::ir::ParityTarget;
use crate::traits::{ParitySession, RenderAndCompare};

/// Sources kept loaded at once when a manifest alternates between them.
const MAX_OPEN_SESSIONS: usize = 4;

/// Whether one loaded and resolved source serves both targets.
pub(crate) fn targets_share_session(a: &ParityTarget, b: &ParityTarget) -> bool {
    a.source == b.source && a.mode == b.mode && a.theme == b.theme && a.viewport == b.viewport
}

/// How many of the leading targets share the session of the first one.
pub(super) fn group_len(targets: &[ParityTarget]) -> usize {
    targets.first().map_or(0, |first| {
        targets
            .iter()
            .take_while(|target| targets_share_session(first, target))
            .count()
    })
}

struct OpenSession<'a> {
    key: ParityTarget,
    session: Box<dyn ParitySession + 'a>,
}

/// The most recently used sessions, the latest one last.
pub(super) struct SessionPool<'a> {
    renderer: &'a dyn RenderAndCompare,
    open: Vec<OpenSession<'a>>,
}

impl<'a> SessionPool<'a> {
    pub(super) fn new(renderer: &'a dyn RenderAndCompare) -> Self {
        Self {
            renderer,
            open: Vec::new(),
        }
    }

    /// The session for the first of `remaining`, opened for every one of them that shares it.
    pub(super) fn open_for(
        &mut self,
        remaining: &[ParityTarget],
    ) -> DesignResult<Option<&dyn ParitySession>> {
        let Some(first) = remaining.first() else {
            return Ok(None);
        };
        let held = self
            .open
            .iter()
            .position(|open| targets_share_session(&open.key, first));
        if let Some(index) = held {
            let used = self.open.remove(index);
            self.open.push(used);
        } else {
            let sharing: Vec<&ParityTarget> = remaining
                .iter()
                .filter(|target| targets_share_session(first, target))
                .collect();
            if self.open.len() == MAX_OPEN_SESSIONS {
                self.open.remove(0);
            }
            let Some(session) = self.renderer.open_parity_session(&sharing)? else {
                return Ok(None);
            };
            self.open.push(OpenSession {
                key: first.clone(),
                session,
            });
        }
        Ok(self.open.last().map(|open| &*open.session))
    }
}
