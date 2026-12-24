//! Parts of paints that no renderer draws yet.

use crate::ir::{CapabilityDiagnostic, Paint, PaintKind};

/// Says what is missing where `paint` is drawn without a part of it.
pub(crate) fn paint_approximation(paint: &Paint, node_id: &str) -> Option<CapabilityDiagnostic> {
    let message = match &paint.kind {
        PaintKind::Image { rotation, .. } if rotation.rem_euclid(360.0) != 0.0 => {
            format!("an image that is turned by {rotation} degrees is drawn upright")
        }
        _ => return None,
    };
    Some(CapabilityDiagnostic {
        code: "PaintApproximated".to_owned(),
        node_id: Some(node_id.to_owned()),
        message,
    })
}
