use std::ops::Range;

use super::record_boolean::test_support::{node, record_with, solid};
use super::record_ctx::RecordContext;
use super::record_scene::{record_drop_shadows, record_inner_shadows};
use super::record_silhouette::{SilhouetteUse, record_silhouette};
use super::*;
use crate::ir::{CornerRadii, Effect, EffectKind, NodeKind, NodeRecord, ResolvedView};

const SIZE: [f32; 2] = [40.0, 30.0];

fn card(radius: f32) -> NodeRecord {
    let mut card = node("card", NodeKind::Rectangle, [0.0, 0.0, 40.0, 30.0], &[]);
    card.corner_radii = CornerRadii {
        top_left: radius,
        top_right: radius,
        bottom_right: radius,
        bottom_left: radius,
    };
    card.fills = vec![solid(0.5)];
    let color = ColorRgba::default();
    let kinds = [
        EffectKind::DropShadow {
            color,
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 4.0,
            spread: 3.0,
            show_shadow_behind_node: false,
        },
        EffectKind::InnerShadow {
            color,
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 4.0,
            spread: 3.0,
        },
    ];
    card.effects = kinds
        .map(|kind| Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        })
        .into();
    card
}

/// The outline of `card` as a plain path and as a rounded rect.
fn sources(ctx: &mut RecordContext<'_>, card: &NodeRecord) -> DesignResult<[EffectSource; 2]> {
    let [w, h] = SIZE;
    let outline = ctx.build_node_path_for_ctx(card, w, h)?.unwrap();
    let path = ctx.push_skia_path(&outline)?;
    let fill_rule = PathFillRule::NonZero;
    let mut transform = Transform2D::identity();
    (transform.m02, transform.m12) = (10.0, 20.0);
    Ok([
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        },
        EffectSource::RoundRect {
            path,
            rect: [0.0, 0.0, w, h],
            radius: card.corner_radii.top_left,
            fill_rule,
            transform,
            is_circle: false,
        },
    ])
}

#[test]
fn a_round_rect_holds_the_spread_and_its_path_does_not() {
    let card = card(8.0);
    let list = record_with(vec![card.clone()], &ResolvedView::default(), |ctx| {
        let [path, _] = sources(ctx, &card)?;
        record_drop_shadows(ctx, &card, path, SIZE)?;
        record_inner_shadows(ctx, &card, path, SIZE)
    });
    let [
        PaintCmd::DropShadow { source: drop, .. },
        PaintCmd::InnerShadow { source: inner, .. },
    ] = list.commands[..]
    else {
        panic!("expected two shadows, got {:?}", list.commands);
    };
    let grown = [
        (drop, [-3.0, -3.0, 43.0, 33.0], 11.0),
        (inner, [3.0, 3.0, 37.0, 27.0], 5.0),
    ];
    for (source, want_rect, want_radius) in grown {
        let EffectSource::RoundRect {
            path, rect, radius, ..
        } = source
        else {
            panic!("expected a rounded rect, got {source:?}");
        };
        assert_eq!((rect, radius), (want_rect, want_radius));
        assert_eq!(list.path(path).unwrap().bounds, [0.0, 0.0, 40.0, 30.0]);
    }
}

#[test]
fn a_round_rect_belongs_to_the_silhouette_like_its_path() {
    let card = card(0.0);
    let nodes = vec![card.clone()];
    record_with(nodes, &ResolvedView::default(), |ctx| {
        let [path, rect] = sources(ctx, &card)?;
        let nothing: Range<usize> = 0..0;
        let alone = record_silhouette(
            ctx,
            &card,
            Some(rect),
            nothing.clone(),
            SilhouetteUse::Shadow,
        )?;
        assert_eq!(alone, Some(path));
        assert_eq!(
            record_silhouette(ctx, &card, None, nothing, SilhouetteUse::Shadow)?,
            None
        );
        Ok(())
    });
}
