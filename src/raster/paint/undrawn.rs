//! Parts of paints that no renderer draws yet, or not as Figma does.

use crate::ir::{
    CapabilityDiagnostic, INTERPOLATION_SPACES, ImageFilters, ImageScaleMode, Paint, PaintKind,
    names_of,
};
use crate::raster::exact::image_levels::QuarterTurns;

/// What draws the paint. An SVG draws images upright and adjusts them with the filters of its viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Output {
    Pixels,
    Svg,
}

/// Says for each part of `paint` that is missing or differs what is drawn instead.
pub(crate) fn paint_approximations(
    paint: &Paint,
    node_id: &str,
    output: Output,
) -> impl Iterator<Item = CapabilityDiagnostic> {
    let instead = match &paint.kind {
        PaintKind::Image {
            rotation,
            scale_mode,
            ..
        } => match (QuarterTurns::of_degrees(*rotation), output) {
            (Some(turns), _) if turns.is_none() => None,
            (None, _) | (_, Output::Svg) => Some(format!(
                "an image that is turned by {rotation} degrees is drawn upright"
            )),
            (Some(_), Output::Pixels) if *scale_mode != ImageScaleMode::Fill => Some(format!(
                "an image that is turned by {rotation} degrees and does not fill its box may lie elsewhere in Figma"
            )),
            (Some(_), Output::Pixels) => None,
        },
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
        } if output == Output::Svg && *filters != ImageFilters::default() => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_image_is_reported_where_it_is_not_drawn_as_in_figma() {
        let count = |rotation, scale_mode, turned| {
            let kind = PaintKind::Image {
                asset_hash: "photo".to_owned(),
                scale_mode,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                rotation,
            };
            let paint = Paint {
                kind,
                ..Paint::default()
            };
            paint_approximations(&paint, "n", turned).count()
        };
        use ImageScaleMode::{Fill, Tile};
        use Output::{Pixels, Svg};
        let found = [90.0, 360.0, 45.0].map(|turn| {
            [(Fill, Pixels), (Tile, Pixels), (Fill, Svg)].map(|(mode, to)| count(turn, mode, to))
        });
        assert_eq!(found, [[0, 1, 1], [0; 3], [1; 3]]);
    }
}
