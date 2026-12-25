//! Parts of paints that no renderer draws yet, or not as Figma does.

use crate::ir::{
    CapabilityDiagnostic, INTERPOLATION_SPACES, ImageFilters, Paint, PaintKind, names_of,
};

/// Says for each part of `paint` that is missing or differs what is drawn instead.
pub(crate) fn paint_approximations(
    paint: &Paint,
    node_id: &str,
) -> impl Iterator<Item = CapabilityDiagnostic> {
    let instead = match &paint.kind {
        PaintKind::Image { rotation, .. } if rotation.rem_euclid(360.0) != 0.0 => Some(format!(
            "an image that is turned by {rotation} degrees is drawn upright"
        )),
        kind => kind
            .interpolation()
            .filter(|own| !own.is_default())
            .map(|own| {
                let (_, space) = names_of(own.space, &INTERPOLATION_SPACES);
                format!(
                    "a gradient that mixes its colors in {space} is drawn in the space of the document"
                )
            }),
    };
    let adjusted = match &paint.kind {
        PaintKind::Image {
            filters: Some(filters),
            ..
        } if *filters != ImageFilters::default() => {
            Some("the adjustments of an image only come close to Figma's".to_owned())
        }
        _ => None,
    };
    let node_id = node_id.to_owned();
    let messages = [instead, adjusted].into_iter().flatten();
    messages.map(move |message| CapabilityDiagnostic {
        code: "PaintApproximated".to_owned(),
        node_id: Some(node_id.clone()),
        message,
    })
}
