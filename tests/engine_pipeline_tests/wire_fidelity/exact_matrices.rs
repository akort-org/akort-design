//! A placement comes back with all its digits, although the text says it as an angle.

use super::*;

fn bits(t: Transform2D) -> [u32; 6] {
    [t.m00, t.m01, t.m02, t.m10, t.m11, t.m12].map(|v| (v + 0.0).to_bits())
}

#[test]
fn a_stated_transform_keeps_every_digit() {
    for (name, [m00, m01, m02, m10, m11, m12]) in [
        ("slant", [0.8660254, 0.5, 20.3, -0.5, 0.8660254, 31.7]),
        (
            "quarter",
            [-4.371139e-8, -1.0, 87.10673, 1.0, -4.371139e-8, 3.2],
        ),
        (
            "mirrored",
            [-0.8191521, 0.57357645, 90.01, 0.57357645, 0.8191521, 12.345],
        ),
        (
            "steep",
            [0.17364822, 0.98480767, 41.0, -0.98480767, 0.17364822, 77.77],
        ),
        ("sheared", [0.8660254, 0.50012, 20.3, -0.5, 0.8660254, 31.7]),
    ] {
        let children = format!(
            r##"rect "{name}" id="{name}" transform=[{m00}, {m01}, {m02}, {m10}, {m11}, {m12}] w=33.3 h=17.1 fill=#ff0000"##
        );
        let stated = Transform2D {
            m00,
            m01,
            m02,
            m10,
            m11,
            m12,
        };
        let wire = stable(&children);
        assert_eq!(bits(wire.transform(name)), bits(stated), "{name}");
    }
}

#[test]
fn an_angle_alone_needs_no_matrix() {
    let source = r##"design "D" version=1 {
  page "P" id="p" {
    rect "A" id="a" x=10 y=20 w=40 h=30 rotation=30 fill=#ff0000
  }
}
"##;
    let text = text_of(&compile(source));
    assert!(text.contains("rotation=30"), "{text}");
    assert_eq!(text_of(&compile(&text)), text);
}

#[test]
fn a_moved_node_keeps_the_digits_of_its_turn() {
    let wire = stable(
        r##"rect "a" id="a" x=100 y=50 w=40 h=30 rotation=-30 matrix=[0.8660253, 0.5, 5, -0.5, 0.8660253, 6] fill=#ff0000"##,
    );
    let found = wire.transform("a");
    assert_eq!((found.m00, found.m11), (0.8660253, 0.8660253));
    assert!(found.m02 > 90.0, "{found:?}");
}

#[test]
fn a_matrix_that_turns_otherwise_is_an_error() {
    let dir = TempDir::new().expect("tempdir");
    let source = r##"design "D" version=1 {
  page "P" id="p" {
    rect "A" id="a" x=1 y=2 w=40 h=30 rotation=10 matrix=[0.8660254, 0.5, 5, -0.5, 0.8660254, 6] fill=#ff0000
  }
}
"##;
    write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
    let engine = akort_design::engine::DesignEngine::new(dir.path()).expect("engine");
    let error = engine
        .compile_to_fig("doc.akdesign", None, None)
        .unwrap_err();
    assert!(
        error.to_string().contains("`matrix` does not fit"),
        "{error}"
    );
}
