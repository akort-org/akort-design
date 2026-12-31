use super::*;
use crate::ir::Transform2D;

fn rect(at: [f32; 4], rotation: f32) -> NodeRecord {
    let [x, y, width, height] = at;
    NodeRecord {
        transform: Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        },
        width,
        height,
        rotation,
        ..NodeRecord::default()
    }
}

/// The corners of the operand in its boolean: scaled by `scale` after its turn, and as the box that stands for that.
fn corners(node: &NodeRecord, [sx, sy]: [f32; 2]) -> [Vec<(f32, f32)>; 2] {
    let own = scale_operand(node, [sx, sy]);
    let place = |x, y, w, h| build_local_transform2d(x, y, w, h, node);
    let stated = place(
        node.transform.m02,
        node.transform.m12,
        node.width,
        node.height,
    );
    let scaled = place(own.x, own.y, own.width, own.height);
    let units = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    let want = units.map(|(u, v)| {
        let (x, y) = transform_point_2d(stated, u * node.width, v * node.height);
        (x * sx, y * sy)
    });
    let got = units.map(|(u, v)| transform_point_2d(scaled, u * own.width, v * own.height));
    [want.into(), got.into()]
}

fn is_exact(node: &NodeRecord, scale: [f32; 2]) -> bool {
    let [want, got] = corners(node, scale);
    want.iter()
        .zip(&got)
        .all(|(a, b)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3)
}

#[test]
fn quarter_turns_and_flips_scale_exactly_on_each_axis() {
    for rotation in [0.0, 90.0, 180.0, -90.0, 270.0] {
        for (flip_x, flip_y) in [(false, false), (true, false), (false, true)] {
            let mut node = rect([10.0, 15.0, 20.0, 10.0], rotation);
            (node.flip_x, node.flip_y) = (flip_x, flip_y);
            let label = format!("{rotation} {flip_x} {flip_y}");
            assert!(is_exact(&node, [4.0, 1.0]), "{label}");
            assert!(is_exact(&node, [0.5, 3.0]), "{label}");
            assert!(!scale_operand(&node, [4.0, 1.0]).is_skewed, "{label}");
        }
    }
    let own = scale_operand(&rect([10.0, 15.0, 20.0, 10.0], 90.0), [4.0, 1.0]);
    assert_eq!([own.width, own.height], [20.0, 40.0]);
    assert_eq!(own.scale, [1.0, 4.0]);
}

#[test]
fn one_factor_is_exact_at_any_angle_and_two_are_a_skew() {
    for rotation in [30.0, 45.0, -100.0] {
        let node = rect([10.0, 15.0, 20.0, 10.0], rotation);
        assert!(is_exact(&node, [3.0, 3.0]), "{rotation}");
        assert!(!scale_operand(&node, [3.0, 3.0]).is_skewed);
        assert!(scale_operand(&node, [4.0, 1.0]).is_skewed);
        assert!(!is_exact(&node, [4.0, 1.0]), "{rotation}");
    }
}

#[test]
fn layout_may_resize_counts_min_max_and_size_bindings() {
    for key in [
        "width",
        "WIDTH",
        "height",
        "HEIGHT",
        "size",
        "min_width",
        "minWidth",
        "MIN_WIDTH",
        "max_width",
        "maxWidth",
        "MAX_WIDTH",
        "min_height",
        "minHeight",
        "MIN_HEIGHT",
        "max_height",
        "maxHeight",
        "MAX_HEIGHT",
    ] {
        let mut node = rect([0.0, 0.0, 40.0, 40.0], 0.0);
        node.variable_bindings
            .fields
            .insert(key.to_owned(), "$limit".to_owned());
        assert!(layout_may_resize(&node, None), "{key}");
    }
    for key in ["fill", "opacity", "padding", "corner_radius"] {
        let mut node = rect([0.0, 0.0, 40.0, 40.0], 0.0);
        node.variable_bindings
            .fields
            .insert(key.to_owned(), "$tok".to_owned());
        assert!(!layout_may_resize(&node, None), "{key}");
    }
}
