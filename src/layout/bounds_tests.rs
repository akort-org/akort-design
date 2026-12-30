use super::*;
use crate::ir::{BlendMode, ColorRgba, Effect};

fn node(kind: NodeKind) -> NodeRecord {
    NodeRecord {
        kind,
        ..NodeRecord::default()
    }
}

fn with_shadow(mut node: NodeRecord) -> NodeRecord {
    node.effects.push(Effect {
        visible: true,
        kind: EffectKind::DropShadow {
            color: ColorRgba::default(),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 2.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        blend_mode: BlendMode::Normal,
        color_token: None,
    });
    node
}

fn at(x: f32, y: f32) -> Transform2D {
    Transform2D {
        m02: x,
        m12: y,
        ..Transform2D::identity()
    }
}

#[test]
fn ink_replaces_the_layout_box_and_keeps_its_fraction() {
    let text = node(NodeKind::Text);
    let boxed = compute_transformed_render_bounds(&text, at(-1.0, 0.0), 106.0, 16.0, &[]);
    assert_eq!(boxed, (-1.0, 0.0, 106.0, 16.0));
    let ink = [0.75, 3.0, 105.5, 14.0];
    let inked = compute_ink_render_bounds(&text, at(-1.0, 0.0), ink, &[]);
    assert_eq!(inked, (-0.25, 3.0, 104.75, 11.0));
    let shadowed = compute_ink_render_bounds(&with_shadow(text), at(-1.0, 0.0), ink, &[]);
    assert_eq!(shadowed, (-2.25, 3.0, 108.75, 17.0));
}

#[test]
fn a_group_is_as_large_as_its_children() {
    let group = node(NodeKind::Group);
    assert_eq!(compute_group_render_bounds(&group, &[]), None);
    let children = [
        (-0.25, 3.0, 100.0, 11.0),
        (f32::NAN, 0.0, 1.0, 1.0),
        (1.0, 20.0, 50.0, 8.0),
    ];
    let hugged = compute_group_render_bounds(&group, &children);
    assert_eq!(hugged, Some((-0.25, 3.0, 100.0, 25.0)));
    let shadowed = compute_group_render_bounds(&with_shadow(group), &children);
    assert_eq!(shadowed, Some((-2.25, 3.0, 104.0, 31.0)));
}

fn matrix(values: [f32; 6]) -> Transform2D {
    let [m00, m01, m02, m10, m11, m12] = values;
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

#[test]
fn the_origin_ignores_rotation_and_flips() {
    let plain = NodeRecord::default();
    // 40 x 20 at 10, 30: a quarter turn, a horizontal flip, a vertical flip, and none.
    for values in [
        [0.0, -1.0, 40.0, 1.0, 0.0, 20.0],
        [-1.0, 0.0, 50.0, 0.0, 1.0, 30.0],
        [1.0, 0.0, 10.0, 0.0, -1.0, 50.0],
        [1.0, 0.0, 10.0, 0.0, 1.0, 30.0],
    ] {
        let origin = unrotated_origin(&plain, matrix(values), 40.0, 20.0);
        assert_eq!(origin, (10.0, 30.0), "{values:?}");
    }
    let scaled = matrix([2.0, 0.0, 7.0, 0.0, 2.0, 8.0]);
    assert_eq!(unrotated_origin(&plain, scaled, 40.0, 20.0), (7.0, 8.0));

    // An instance can skew a layer by a little that is itself a clean quarter turn.
    let skewed = matrix([0.0, -1.0, 40.0, 1.0, 1.2e-4, 20.0]);
    assert_eq!(unrotated_origin(&plain, skewed, 40.0, 20.0), (40.0, 20.0));
    let turned = NodeRecord {
        rotation: 90.0,
        ..NodeRecord::default()
    };
    let (x, y) = unrotated_origin(&turned, skewed, 40.0, 20.0);
    assert!(
        (x - 10.0).abs() < 0.01 && (y - 30.0).abs() < 0.01,
        "{x} {y}"
    );
}

#[test]
fn invert_and_resolve_small_scale_parent_without_cached_world_transform() {
    let parent_world = matrix([0.0005, 0.0, 0.0, 0.0, 0.0005, 0.0]);
    let inv =
        invert_transform2d(parent_world).expect("det 2.5e-7 exceeds tiny_skia (1/4096)^3 limit");
    assert!((inv.m00 - 2000.0).abs() < 1e-2, "{inv:?}");
    assert!((inv.m11 - 2000.0).abs() < 1e-2, "{inv:?}");

    let child = node(NodeKind::Rectangle);
    let bx = LayoutBox {
        x: 10.0,
        y: 20.0,
        width: 30.0,
        height: 40.0,
        ..LayoutBox::default()
    };
    let (world, origin) =
        resolve_node_world_transform(&child, None, Some(bx), parent_world, Some((0.0, 0.0)));
    assert_eq!(origin, (10.0, 20.0));
    assert!(
        (world.m02 - 10.0).abs() < 1e-3 && (world.m12 - 20.0).abs() < 1e-3,
        "child landed at ({}, {}) instead of (10, 20)",
        world.m02,
        world.m12
    );

    // Scale+translate parents below (1/4096)^3 invert via tiny_skia's scale path.
    let tiny_parent = matrix([0.000_003, 0.0, 12.0, 0.0, 0.000_003, 8.0]);
    let child_bx = LayoutBox {
        x: 18.0,
        y: 14.0,
        width: 3_000_000.0,
        height: 3_000_000.0,
        ..LayoutBox::default()
    };
    let (tiny_world, _) =
        resolve_node_world_transform(&child, None, Some(child_bx), tiny_parent, Some((12.0, 8.0)));
    assert!(
        (tiny_world.m02 - 18.0).abs() < 1e-3 && (tiny_world.m12 - 14.0).abs() < 1e-3,
        "tiny-scale child landed at ({}, {}) instead of (18, 14)",
        tiny_world.m02,
        tiny_world.m12
    );

    // Singular, zero-axis, skewed below (1/4096)^3, and overflowing inverses are still refused.
    assert_eq!(invert_transform2d(matrix([0.0; 6])), None);
    assert_eq!(
        invert_transform2d(matrix([1e-6, 0.0, 0.0, 0.0, 0.0, 0.0])),
        None
    );
    assert_eq!(
        invert_transform2d(matrix([1e-6, 1e-7, 0.0, 1e-7, 1e-6, 0.0])),
        None
    );
    assert_eq!(
        invert_transform2d(matrix([1e-4, 0.0, 1e35, 0.0, 1e-4, 0.0])),
        None
    );
}
