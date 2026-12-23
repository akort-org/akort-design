//! Scoped render-only import: one streamed pass indexes the message, a second one copies the records in scope.
#![allow(
    dead_code,
    unused_imports,
    reason = "lane B4 connects the scan to the import and removes this"
)]

pub(crate) mod closure;
pub(crate) mod skeleton;
pub(crate) mod window;

use crate::error::DesignResult;
use crate::ir::{WireBlobSlice, WireByteRange};

pub(crate) use crate::ir::wire_render_only::RetainedMessageBuilder;
pub(crate) use closure::{KeptRecords, select_records};
pub(crate) use skeleton::{NodeSpan, RecordClass, Skeleton, SkeletonBuilder, SkeletonNode};
pub(crate) use window::{MAX_SCAN_WINDOW_BYTES, ScanTotals, scan_message_records};

/// What will be drawn, and so which records an import must keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderScope<'a> {
    Document,
    /// `whole_pages` widens every target to all roots of its page.
    Targets {
        targets: &'a [&'a str],
        whole_pages: bool,
    },
}

impl<'a> RenderScope<'a> {
    /// `None` is the whole document; `whole_pages` is true when a viewport is set, as in `roots_of_targets`.
    pub(crate) fn for_targets(targets: Option<&'a [&'a str]>, whole_pages: bool) -> Self {
        targets.map_or(Self::Document, |targets| Self::Targets {
            targets,
            whole_pages,
        })
    }
}

/// Receives every record and blob of one walk over a message; both passes of an import are sinks.
///
/// Ranges are offsets in the decompressed message. `record_order` and `index` each count up from 0 without gaps.
pub(crate) trait RecordSink {
    /// `bytes` is one whole `NodeChange`, terminator included; REMOVED records are pushed too.
    fn push_record(
        &mut self,
        bytes: &[u8],
        range: WireByteRange,
        record_order: u32,
    ) -> DesignResult<()>;

    /// `payload` is the content of `Blob.bytes`, found at `slice.payload_range`.
    fn push_blob(&mut self, payload: &[u8], slice: WireBlobSlice, index: u32) -> DesignResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_targets_means_the_document() {
        let targets = ["1:2"];
        assert_eq!(RenderScope::for_targets(None, true), RenderScope::Document);
        assert_eq!(
            RenderScope::for_targets(Some(&targets), true),
            RenderScope::Targets {
                targets: &targets,
                whole_pages: true
            }
        );
    }
}
