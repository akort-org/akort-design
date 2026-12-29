//! Tests for rule 2.5, ancestors, `has_more`, depth, rotation/scale/`max_edge`, 64-picture cap, and JSON output.

use std::num::NonZeroUsize;

use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{BlendMode, NodeKind};

use crate::{decode_picture, hit_ids, pixel_at, write_akdesign};

#[test]
fn rule_of_2_5_and_render_pixel_and_context_equality() {
    let src = r##"design "Rule25" version=1 {
  artboard "Board" id="board" x=0 y=0 w=160 h=120 fill=#ffffff {
    frame "PlainParent" id="plain.parent" x=10 y=10 w=60 h=60 {
      rect "FrontOpaque" id="front.opaque" x=10 y=10 w=40 h=40 fill=#2563eb
    }
    frame "HalfParent" id="half.parent" x=80 y=10 w=60 h=60 opacity=0.5 {
      rect "ChildOpaque" id="child.opaque" x=10 y=10 w=40 h=40 fill=#dc2626
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let render_req = RenderRequest::default();
    let rendered = engine
        .render("scene.akdesign", Some("board"), &render_req)
        .expect("render");

    // 1. Plain opaque front hit: element pixel MUST equal composited `rgba`, and `rgba` equals `render`.
    let req_plain = InspectRequest {
        x: 35.0,
        y: 35.0,
        pad_px: 12,
        render: render_req.clone(),
        ..InspectRequest::default()
    };
    let rep_plain = engine
        .inspect_at("scene.akdesign", Some("board"), &req_plain)
        .expect("inspect plain");
    assert_eq!(rep_plain.pixel, [35, 35]);
    assert_eq!(
        rep_plain.rgba,
        pixel_at(&rendered.output.image, 35, 35),
        "inspect rgba must equal render pixel"
    );
    assert_eq!(hit_ids(&rep_plain), ["front.opaque"]);
    let elem = rep_plain.hits[0].element.as_ref().expect("element picture");
    let elem_rgba = decode_picture(elem);
    let rel_x = rep_plain.pixel[0] - elem.origin_px[0];
    let rel_y = rep_plain.pixel[1] - elem.origin_px[1];
    assert_eq!(
        pixel_at(&elem_rgba, rel_x, rel_y),
        rep_plain.rgba,
        "rule 2.5: opaque front element pixel must equal composited rgba"
    );

    // Context crop must match render sub-rect byte for byte.
    let ctx_rgba = decode_picture(&rep_plain.context);
    assert_eq!(rep_plain.context.origin_px, [23, 23]);
    assert_eq!(rep_plain.context.size, [25, 25]);
    for y in 0..ctx_rgba.height {
        for x in 0..ctx_rgba.width {
            assert_eq!(
                pixel_at(&ctx_rgba, x, y),
                pixel_at(
                    &rendered.output.image,
                    rep_plain.context.origin_px[0] + x,
                    rep_plain.context.origin_px[1] + y,
                ),
                "context pixel ({x}, {y}) mismatch"
            );
        }
    }

    // 2. Ancestor with opacity 0.5: composite is blended, effective_opacity is 0.5, element ignores ancestor opacity.
    let req_half = InspectRequest {
        x: 105.0,
        y: 35.0,
        render: render_req,
        ..InspectRequest::default()
    };
    let rep_half = engine
        .inspect_at("scene.akdesign", Some("board"), &req_half)
        .expect("inspect half");
    assert_eq!(rep_half.rgba, pixel_at(&rendered.output.image, 105, 35));
    assert_eq!(hit_ids(&rep_half), ["child.opaque"]);
    assert!((rep_half.hits[0].effective_opacity - 0.5).abs() < 1e-4);
    let half_elem = rep_half.hits[0].element.as_ref().expect("half element");
    let half_elem_rgba = decode_picture(half_elem);
    let px = pixel_at(
        &half_elem_rgba,
        rep_half.pixel[0] - half_elem.origin_px[0],
        rep_half.pixel[1] - half_elem.origin_px[1],
    );
    assert_eq!(
        px,
        [0xdc, 0x26, 0x26, 0xff],
        "element must ignore ancestor opacity"
    );
    assert_ne!(px, rep_half.rgba, "composite reflects ancestor opacity");
}

#[test]
fn ancestors_from_page_inwards_including_outside_standalone_target() {
    let src = r##"design "Ancestors" version=1 {
  page "MainPage" id="p.main" {
    artboard "Screen" id="screen" x=20 y=30 w=200 h=200 fill=#ffffff {
      frame "Outer" id="outer" x=10 y=10 w=160 h=160 opacity=0.8 {
        frame "Inner" id="inner" x=10 y=10 w=120 h=120 opacity=0.5 {
          rect "Leaf" id="leaf" x=10 y=10 w=80 h=80 fill=#16a34a opacity=0.5
        }
      }
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Page target: page has opacity/blend None; Screen, Outer, Inner have Some.
    let page_req = InspectRequest {
        x: 70.0,
        y: 80.0,
        depth: InspectDepth::Front(NonZeroUsize::MIN),
        ..InspectRequest::default()
    };
    let page_rep = engine
        .inspect_at("scene.akdesign", None, &page_req)
        .expect("inspect page");
    assert_eq!(hit_ids(&page_rep), ["leaf"]);
    let page_anc = &page_rep.hits[0].ancestors;
    let ids: Vec<&str> = page_anc.iter().map(|a| a.node_id.as_str()).collect();
    assert_eq!(ids, ["p.main", "screen", "outer", "inner"]);
    assert_eq!(page_anc[0].kind, NodeKind::Canvas);
    assert!(page_anc[0].occurrence_id.is_none());
    assert!(page_anc[0].opacity.is_none());
    assert!(page_anc[0].blend_mode.is_none());
    assert_eq!(page_anc[2].opacity, Some(0.8));
    assert_eq!(page_anc[3].opacity, Some(0.5));
    assert_eq!(page_anc[3].blend_mode, Some(BlendMode::PassThrough));
    assert!((page_rep.hits[0].effective_opacity - 0.2).abs() < 1e-4);

    // Standalone target `inner`: page, screen, and outer are outside target (opacity/blend None), inner is inside (Some).
    let inner_req = InspectRequest {
        x: 30.0,
        y: 30.0,
        depth: InspectDepth::Front(NonZeroUsize::MIN),
        ..InspectRequest::default()
    };
    let inner_rep = engine
        .inspect_at("scene.akdesign", Some("inner"), &inner_req)
        .expect("inspect inner");
    assert_eq!(hit_ids(&inner_rep), ["leaf"]);
    let inner_anc = &inner_rep.hits[0].ancestors;
    let inner_ids: Vec<&str> = inner_anc.iter().map(|a| a.node_id.as_str()).collect();
    assert_eq!(inner_ids, ["p.main", "screen", "outer", "inner"]);
    assert!(inner_anc[0].opacity.is_none());
    assert!(inner_anc[1].opacity.is_none());
    assert!(inner_anc[2].opacity.is_none());
    assert_eq!(inner_anc[3].opacity, Some(0.5));
    // Effective opacity multiplies only nodes inside the rendered picture (`inner` * `leaf` = 0.25).
    assert!((inner_rep.hits[0].effective_opacity - 0.25).abs() < 1e-4);
    // Standalone target sits at page offset (40, 50), so leaf at local (10, 10) has page world_bounds [50, 60, 130, 140].
    assert_eq!(inner_rep.hits[0].world_bounds, [50.0, 60.0, 130.0, 140.0]);
    assert_eq!(inner_rep.hits[0].world_transform.m02, 50.0);
    assert_eq!(inner_rep.hits[0].world_transform.m12, 60.0);
}

#[test]
fn has_more_with_depth_1_3_and_all() {
    let src = r##"design "Stack" version=1 {
  artboard "Board" id="board" x=0 y=0 w=100 h=100 {
    rect "R0" id="r0" x=10 y=10 w=80 h=80 fill=#ef4444
    rect "R1" id="r1" x=10 y=10 w=80 h=80 fill=#f59e0b
    rect "R2" id="r2" x=10 y=10 w=80 h=80 fill=#10b981
    rect "R3" id="r3" x=10 y=10 w=80 h=80 fill=#3b82f6
    rect "R4" id="r4" x=10 y=10 w=80 h=80 fill=#8b5cf6
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let d1 = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 50.0,
                y: 50.0,
                depth: InspectDepth::Front(NonZeroUsize::new(1).unwrap()),
                ..InspectRequest::default()
            },
        )
        .expect("d1");
    assert_eq!(hit_ids(&d1), ["r4"]);
    assert!(d1.has_more);

    let d3 = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 50.0,
                y: 50.0,
                depth: InspectDepth::Front(NonZeroUsize::new(3).unwrap()),
                ..InspectRequest::default()
            },
        )
        .expect("d3");
    assert_eq!(hit_ids(&d3), ["r4", "r3", "r2"]);
    assert!(d3.has_more);

    let d5 = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 50.0,
                y: 50.0,
                depth: InspectDepth::Front(NonZeroUsize::new(5).unwrap()),
                ..InspectRequest::default()
            },
        )
        .expect("d5");
    assert_eq!(hit_ids(&d5), ["r4", "r3", "r2", "r1", "r0"]);
    assert!(!d5.has_more);

    let all = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 50.0,
                y: 50.0,
                depth: InspectDepth::All,
                ..InspectRequest::default()
            },
        )
        .expect("all");
    assert_eq!(hit_ids(&all), ["r4", "r3", "r2", "r1", "r0"]);
    assert!(!all.has_more);
}

#[test]
fn rotated_scaled_nodes_scales_and_max_edge() {
    let src = r##"design "Transforms" version=1 {
  component "Badge" id="comp.badge" w=40 h=40 {
    rect "Mark" id="comp.badge.mark" x=10 y=10 w=20 h=20 constraints=[scale, scale] fill=#10b981
  }
  artboard "Board" id="board" x=0 y=0 w=200 h=100 clip=true {
    rect "Rot" id="rot" x=40 y=20 w=40 h=40 rotate=45 fill=#ef4444
    instance "Scaled" id="scaled" component="comp.badge" x=10 y=60 w=80 h=30
    rect "Right" id="right" x=120 y=20 w=60 h=60 fill=#2563eb
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Rotated square: center of rotated diamond hits, corner of its AABB misses.
    let rot_hit = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 60.0,
                y: 40.0,
                ..InspectRequest::default()
            },
        )
        .expect("rot hit");
    assert_eq!(hit_ids(&rot_hit), ["rot"]);
    assert_eq!(rot_hit.hits[0].local_bounds, [0.0, 0.0, 40.0, 40.0]);
    assert!(
        rot_hit.hits[0].world_transform.m01.abs() > 0.5,
        "expected rotation in world_transform: {:?}",
        rot_hit.hits[0].world_transform
    );

    // Scaled child inside resized instance: 20x20 at (10,10) in 40x40 scales to [30..70, 67.5..82.5].
    let scaled_hit = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 50.0,
                y: 75.0,
                ..InspectRequest::default()
            },
        )
        .expect("scaled hit");
    assert_eq!(hit_ids(&scaled_hit), ["comp.badge.mark"]);
    assert_eq!(scaled_hit.hits[0].world_bounds, [30.0, 67.5, 70.0, 82.5]);
    let scaled_miss = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 20.0,
                y: 75.0,
                ..InspectRequest::default()
            },
        )
        .expect("scaled miss");
    assert!(hit_ids(&scaled_miss).is_empty());

    // Scales 0.5, 1.0, 2.0 on `right` at (150, 50).
    for (scale, expected_size, expected_px) in [
        (0.5_f32, [100, 50], [75, 25]),
        (1.0_f32, [200, 100], [150, 50]),
        (2.0_f32, [400, 200], [300, 100]),
    ] {
        let req = InspectRequest {
            x: 150.0,
            y: 50.0,
            render: RenderRequest {
                scale,
                ..RenderRequest::default()
            },
            ..InspectRequest::default()
        };
        let rep = engine
            .inspect_at("scene.akdesign", Some("board"), &req)
            .expect("scaled inspect");
        assert_eq!(rep.scale_applied, scale);
        assert_eq!(rep.picture_size, expected_size);
        assert_eq!(rep.pixel, expected_px);
        assert_eq!(hit_ids(&rep), ["right"]);
        let elem = rep.hits[0].element.as_ref().expect("element");
        let rgba = decode_picture(elem);
        assert_eq!(
            pixel_at(
                &rgba,
                rep.pixel[0] - elem.origin_px[0],
                rep.pixel[1] - elem.origin_px[1]
            ),
            rep.rgba
        );
    }

    // max_edge clamping: scale=2.0 on 200x100 with max_edge=100 clamps scale to 0.5 (100x50).
    let clamped = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 150.0,
                y: 50.0,
                render: RenderRequest {
                    scale: 2.0,
                    max_edge: Some(100),
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("max_edge inspect");
    assert!((clamped.scale_applied - 0.5).abs() < 1e-5);
    assert_eq!(clamped.picture_size, [100, 50]);
    assert_eq!(clamped.pixel, [75, 25]);
    assert_eq!(hit_ids(&clamped), ["right"]);
}

#[test]
fn more_than_64_hits_limits_pictures_and_json_has_no_picture_bytes() {
    let mut src = String::from(
        "design \"Many\" version=1 {\n  artboard \"Board\" id=\"board\" x=0 y=0 w=60 h=60 {\n",
    );
    for i in 0..66 {
        src.push_str(&format!(
            "    rect \"R{i}\" id=\"r.{i}\" x=10 y=10 w=40 h=40 fill=#3b82f6\n"
        ));
    }
    src.push_str("  }\n}\n");

    let dir = write_akdesign(&src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 30.0,
                y: 30.0,
                depth: InspectDepth::All,
                ..InspectRequest::default()
            },
        )
        .expect("inspect 66 hits");

    assert_eq!(report.hits.len(), 66);
    assert!(!report.has_more);
    for hit in &report.hits[..64] {
        assert!(
            hit.element.is_some(),
            "hit {} should have element",
            hit.node_id
        );
    }
    for hit in &report.hits[64..] {
        assert!(
            hit.element.is_none(),
            "hit {} past 64 must have element None",
            hit.node_id
        );
        assert!(
            report.diagnostics.iter().any(|d| {
                d.code == "InspectPicturesLimited"
                    && d.node_id.as_deref() == Some(hit.node_id.as_str())
            }),
            "expected InspectPicturesLimited naming {}",
            hit.node_id
        );
    }

    // JSON serialization must exclude all PNG bytes while keeping metadata and flattened NodeDetails.
    let json = serde_json::to_string(&report).expect("serialize InspectReport");
    assert!(
        !json.contains("png_bytes"),
        "JSON must not contain png_bytes"
    );
    assert!(
        json.contains("\"origin_px\""),
        "JSON must contain origin_px"
    );
    assert!(json.contains("\"size\""), "JSON must contain size");
    assert!(
        json.contains("\"fills\""),
        "JSON must contain flattened NodeDetails"
    );
    let raw_png_total: usize = report.context.png_bytes.len()
        + report
            .hits
            .iter()
            .filter_map(|h| h.element.as_ref())
            .map(|p| p.png_bytes.len())
            .sum::<usize>();
    assert!(raw_png_total > 0);
    // Spot-check that PNG magic bytes are not encoded into the JSON text.
    assert!(!json.contains("[137,80,78,71"));
}
