//! Parts of paints that no renderer draws yet.

use crate::ir::{CapabilityDiagnostic, INTERPOLATION_SPACES, Paint, PaintKind, names_of};

/// Says what is missing where `paint` is drawn without a part of it.
pub(crate) fn paint_approximation(paint: &Paint, node_id: &str) -> Option<CapabilityDiagnostic> {
    let message = match &paint.kind {
        PaintKind::Image { rotation, .. } if rotation.rem_euclid(360.0) != 0.0 => {
            format!("an image that is turned by {rotation} degrees is drawn upright")
        }
        kind => {
            let own = kind.interpolation().filter(|own| !own.is_default())?;
            let (_, space) = names_of(own.space, &INTERPOLATION_SPACES);
            format!(
                "a gradient that mixes its colors in {space} is drawn in the space of the document"
            )
        }
    };
    Some(CapabilityDiagnostic {
        code: "PaintApproximated".to_owned(),
        node_id: Some(node_id.to_owned()),
        message,
    })
}
