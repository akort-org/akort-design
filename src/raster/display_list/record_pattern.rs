use crate::error::DesignResult;
use crate::ir::{NodeRecord, Paint, Transform2D};

use super::record_ctx::RecordContext;
use super::{PathFillRule, PathId};

/// `Ok(true)`: pattern fill recorded, caller skips the plain fill; `Ok(false)`: not handled, caller records it as before.
pub(super) fn try_record_pattern_fill(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    fill: &Paint,
    targets: &[(PathId, PathFillRule)],
    transform: Transform2D,
    node_size: [f32; 2],
) -> DesignResult<bool> {
    let _ = (ctx, node, fill, targets, transform, node_size);
    Ok(false)
}
