use tiny_skia::Rect;

use crate::ir::{AkDesignDocument, ResolvedView};
use crate::layout::ResolvedOccurrence;

/// Node-space rectangle of the glyphs drawn for a text occurrence; on `None` (not known) callers keep the layout box.
#[expect(dead_code, reason = "the shadow and layer bounds do not call it yet")]
pub(crate) fn text_ink_bounds(
    _doc: &AkDesignDocument,
    _resolved: &ResolvedView,
    _occ: &ResolvedOccurrence<'_>,
    _width: f32,
    _height: f32,
) -> Option<Rect> {
    None
}
