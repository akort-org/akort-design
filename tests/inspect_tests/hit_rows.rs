//! Table 2.4 hit-testing rows verified at the `InspectReport` level.

use std::num::NonZeroUsize;

use akort_design::engine::DesignEngine;
use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::ir::{MaskKind, NodeKind};
use akort_design::linker::sha256_hex;
use akort_design::raster::display_list::ClipKind;

use crate::{hit_ids, make_png, write_akdesign, write_file};

fn inspect_all(
    engine: &DesignEngine,
    file: &str,
    node: Option<&str>,
    x: f32,
    y: f32,
) -> akort_design::engine::inspect::InspectReport {
    let req = InspectRequest {
        x,
        y,
        depth: InspectDepth::All,
        ..InspectRequest::default()
    };
    engine.inspect_at(file, node, &req).expect("inspect_at")
}

#[test]
fn row_1_shapes_strokes_dashes_arrows_and_booleans() {
    let src = r##"design "Shapes" version=1 {
  artboard "Board" id="board" x=0 y=0 w=400 h=260 clip=true {
    rect "Rounded" id="s.round" x=10 y=10 w=60 h=60 radius=24 fill=#ef4444
    ellipse "Circle" id="s.circle" x=80 y=10 w=60 h=60 fill=#3b82f6
    vector "Tri" id="s.tri" x=150 y=10 w=60 h=60 path="M0 0 L60 0 L60 60 Z" fill=#10b981
    rect "OutsideStroke" id="s.outstroke" x=230 y=20 w=40 h=40 {
      stroke #f59e0b weight=10 align=outside
    }
    line "Dashed" id="s.dash" x=10 y=105 w=100 h=0 {
      stroke #8b5cf6 weight=8 align=center dash=[20, 20]
    }
    vector "Arrow" id="s.arrow" x=140 y=100 w=80 h=40 path="M10 20 L60 20" {
      stroke #06b6d4 weight=12 align=center cap=triangle-arrow
      vertex last cap=triangle-arrow
    }
    boolean "Cutout" id="s.bool" x=240 y=90 w=80 h=80 op=subtract fill=#ec4899 {
      rect "Base" id="s.bool.base" x=0 y=0 w=80 h=80 fill=#ec4899
      rect "Hole" id="s.bool.hole" x=20 y=20 w=40 h=40 fill=#000000
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Rounded corner: center hits, clipped corner misses.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            40.0,
            40.0
        )),
        ["s.round"]
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            11.0,
            11.0
        ))
        .is_empty()
    );

    // Ellipse: center hits, exterior corner misses.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            110.0,
            40.0
        )),
        ["s.circle"]
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            82.0,
            12.0
        ))
        .is_empty()
    );

    // Vector triangle: upper-right hits, lower-left misses.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            195.0,
            20.0
        )),
        ["s.tri"]
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            160.0,
            60.0
        ))
        .is_empty()
    );

    // Outside stroke: stroke band hits, hollow center misses.
    let out_rep = inspect_all(&engine, "scene.akdesign", Some("board"), 225.0, 40.0);
    assert_eq!(hit_ids(&out_rep), ["s.outstroke"]);
    assert_eq!(out_rep.rgba, [245, 158, 11, 255]);
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            250.0,
            40.0
        ))
        .is_empty()
    );

    // Dashed stroke: dash segments hit, dash gap misses.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            14.0,
            100.0
        )),
        ["s.dash"]
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            27.0,
            100.0
        ))
        .is_empty()
    );
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            45.0,
            100.0
        )),
        ["s.dash"]
    );

    // Arrow head: shaft and arrow tip hit.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            195.0,
            120.0
        )),
        ["s.arrow"]
    );

    // Boolean subtract: reports operation node (never operands), hole misses.
    let bool_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 250.0, 100.0);
    assert_eq!(hit_ids(&bool_hit), ["s.bool"]);
    assert_eq!(bool_hit.hits[0].details.kind, NodeKind::BooleanOperation);
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            280.0,
            130.0
        ))
        .is_empty()
    );
}

#[test]
fn rows_2_3_4_clips_and_masks_never_hit_mask_layer() {
    let src = r##"design "ClipsAndMasks" version=1 {
  artboard "Board" id="board" x=0 y=0 w=360 h=120 {
    frame "ClipBox" id="clip.box" x=10 y=10 w=40 h=80 clip=true {
      rect "Clipped" id="clip.child" x=0 y=0 w=80 h=80 fill=#ef4444
    }
    frame "VecMaskGroup" id="vmask.grp" x=100 y=10 w=80 h=80 {
      rect "VecMask" id="vmask.layer" x=0 y=0 w=40 h=80 fill=#ffffff mask=vector
      rect "VecTarget" id="vmask.target" x=0 y=0 w=80 h=80 fill=#3b82f6
    }
    frame "AlphaMaskGroup" id="amask.grp" x=190 y=10 w=80 h=80 {
      rect "AlphaMask" id="amask.layer" x=0 y=0 w=40 h=80 fill=#ffffff80 mask=alpha
      rect "AlphaTarget" id="amask.target" x=0 y=0 w=80 h=80 fill=#10b981
    }
    frame "LumMaskGroup" id="lmask.grp" x=280 y=10 w=80 h=80 {
      frame "LumMask" id="lmask.layer" x=0 y=0 w=80 h=80 mask=luminance {
        rect "LumBright" id="lmask.bright" x=0 y=0 w=40 h=80 fill=#ffffff
        rect "LumDark" id="lmask.dark" x=40 y=0 w=40 h=80 fill=#000000
      }
      rect "LumTarget" id="lmask.target" x=0 y=0 w=80 h=80 fill=#f59e0b
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Clip: inside hits with ClipScope, outside misses.
    let inside_clip = inspect_all(&engine, "scene.akdesign", Some("board"), 30.0, 50.0);
    assert_eq!(hit_ids(&inside_clip), ["clip.child"]);
    assert!(
        inside_clip.hits[0].clips.iter().any(|c| {
            c.kind == ClipKind::Clip
                && c.owner.as_ref().map(|o| o.as_str()) == Some("board/clip.box")
        }),
        "expected Clip owned by board/clip.box, got clips={:?}",
        inside_clip.hits[0].clips
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            70.0,
            50.0
        ))
        .is_empty()
    );

    // Vector mask: inside hits target (never mask layer), clips names mask layer; outside misses.
    let inside_vm = inspect_all(&engine, "scene.akdesign", Some("board"), 120.0, 50.0);
    assert_eq!(hit_ids(&inside_vm), ["vmask.target"]);
    assert!(inside_vm.hits[0].clips.iter().any(|c| {
        c.kind == ClipKind::Mask(MaskKind::Vector)
            && c.owner.as_ref().map(|o| o.as_str()) == Some("board/vmask.grp/vmask.layer")
    }));
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            160.0,
            50.0
        ))
        .is_empty()
    );

    // Alpha mask: inside hits target (never mask layer), clips names mask layer; outside misses.
    let inside_am = inspect_all(&engine, "scene.akdesign", Some("board"), 210.0, 50.0);
    assert_eq!(hit_ids(&inside_am), ["amask.target"]);
    assert!(inside_am.hits[0].clips.iter().any(|c| {
        c.kind == ClipKind::Mask(MaskKind::Alpha)
            && c.owner.as_ref().map(|o| o.as_str()) == Some("board/amask.grp/amask.layer")
    }));
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            250.0,
            50.0
        ))
        .is_empty()
    );

    // Luminance mask: bright half hits target (never mask layer), dark half misses.
    let inside_lm = inspect_all(&engine, "scene.akdesign", Some("board"), 300.0, 50.0);
    assert_eq!(hit_ids(&inside_lm), ["lmask.target"]);
    assert!(inside_lm.hits[0].clips.iter().any(|c| {
        c.kind == ClipKind::Mask(MaskKind::Luminance)
            && c.owner.as_ref().map(|o| o.as_str()) == Some("board/lmask.grp/lmask.layer")
    }));
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            340.0,
            50.0
        ))
        .is_empty()
    );
}

#[test]
fn row_6_unfilled_frame_and_group_not_hit_but_in_ancestors() {
    let src = r##"design "Unfilled" version=1 {
  artboard "Board" id="board" x=0 y=0 w=120 h=120 {
    frame "OuterFrame" id="outer.frame" x=10 y=10 w=100 h=100 {
      group "InnerGroup" id="inner.group" x=10 y=10 w=80 h=80 {
        rect "Dot" id="dot" x=20 y=20 w=40 h=40 fill=#2563eb
      }
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Empty region inside unfilled frame/group has no hits.
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            15.0,
            15.0
        ))
        .is_empty()
    );

    // Dot hits only itself, with unfilled frame and group in ancestors.
    let report = inspect_all(&engine, "scene.akdesign", Some("board"), 60.0, 60.0);
    assert_eq!(hit_ids(&report), ["dot"]);
    let anc_ids: Vec<&str> = report.hits[0]
        .ancestors
        .iter()
        .map(|a| a.node_id.as_str())
        .collect();
    assert!(anc_ids.contains(&"outer.frame"), "{anc_ids:?}");
    assert!(anc_ids.contains(&"inner.group"), "{anc_ids:?}");
}

#[test]
fn row_7_transparent_image_and_fading_gradient_hit() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // Left half transparent, right half opaque red.
    let half_png = make_png(40, 40, |x, _| {
        if x < 20 {
            [0, 0, 0, 0]
        } else {
            [220, 38, 38, 255]
        }
    });
    let half_hash = sha256_hex(&half_png);
    write_file(dir.path(), &format!("assets/{half_hash}.png"), &half_png);

    // Completely transparent image: still hits, but element picture is None with no diagnostic.
    let clear_png = make_png(40, 40, |_, _| [0, 0, 0, 0]);
    let clear_hash = sha256_hex(&clear_png);
    write_file(dir.path(), &format!("assets/{clear_hash}.png"), &clear_png);

    let src = format!(
        r##"design "TransparentPaints" version=1 {{
  artboard "Board" id="board" x=0 y=0 w=200 h=80 {{
    rect "HalfImg" id="img.half" x=10 y=20 w=40 h=40 {{
      fill image "{half_hash}"
    }}
    rect "ClearImg" id="img.clear" x=60 y=20 w=40 h=40 {{
      fill image "{clear_hash}"
    }}
    rect "FadeGrad" id="grad.fade" x=110 y=20 w=80 h=40 {{
      fill linear(#ff0000ff 0.0, #ff000000 1.0)
    }}
  }}
}}
"##
    );
    write_file(dir.path(), "scene.akdesign", src.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Transparent half of an image still counts as a hit.
    let half_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 15.0, 40.0);
    assert_eq!(hit_ids(&half_hit), ["img.half"]);
    assert_eq!(half_hit.rgba, [0, 0, 0, 0]);
    assert!(half_hit.hits[0].element.is_some());

    // Fully transparent image hits, leaves element None, and emits no Inspect* diagnostic.
    let clear_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 80.0, 40.0);
    assert_eq!(hit_ids(&clear_hit), ["img.clear"]);
    assert!(clear_hit.hits[0].element.is_none());
    assert!(
        !clear_hit
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with("Inspect")),
        "invisible hit must not emit Inspect diagnostic: {:?}",
        clear_hit.diagnostics
    );

    // Faded-out end of a gradient still counts as a hit.
    let grad_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 188.0, 40.0);
    assert_eq!(hit_ids(&grad_hit), ["grad.fade"]);
}

#[test]
fn rows_8_9_10_effects_blurred_rect_and_inlined_child() {
    let src = r##"design "EffectsAndClosedForms" version=1 {
  artboard "Board" id="board" x=0 y=0 w=360 h=140 {
    rect "Shadowed" id="fx.shadow" x=20 y=20 w=40 h=40 fill=#ef4444 {
      shadow x=40 y=0 blur=8 spread=0 color=#000000ff
    }
    rect "BlurredRect" id="fx.blurrect" x=120 y=20 w=40 h=40 fill=#3b82f6 {
      blur 12
    }
    frame "BareBlurFrame" id="fx.blurframe" x=220 y=20 w=40 h=40 {
      blur 12
      rect "LoneChild" id="fx.inlined" x=0 y=0 w=40 h=40 fill=#10b981
    }
    rect "GlassOnly" id="fx.glass" x=290 y=20 w=40 h=40 {
      glass
    }
    rect "NoiseOnly" id="fx.noise" x=290 y=80 w=40 h=40 {
      noise mono size=2
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Drop shadow halo has no hit surface of its own; rect itself hits.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            40.0,
            40.0
        )),
        ["fx.shadow"]
    );
    let shadow_halo = inspect_all(&engine, "scene.akdesign", Some("board"), 80.0, 40.0);
    assert!(
        hit_ids(&shadow_halo).is_empty(),
        "shadow halo must not hit: {:?}",
        hit_ids(&shadow_halo)
    );
    assert!(shadow_halo.rgba[3] > 0, "shadow halo should be visible");

    // Closed-form blurred rectangle: sharp outline hits, blur halo outside does not.
    assert_eq!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            140.0,
            40.0
        )),
        ["fx.blurrect"]
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            170.0,
            40.0
        ))
        .is_empty()
    );

    // Bare blurred frame with lone child: hits the inlined child with element: None + InspectElementUnavailable.
    let inlined = inspect_all(&engine, "scene.akdesign", Some("board"), 240.0, 40.0);
    assert_eq!(hit_ids(&inlined), ["fx.inlined"]);
    assert!(inlined.hits[0].element.is_none());
    assert!(
        inlined.hits[0]
            .ancestors
            .iter()
            .any(|a| a.node_id.as_str() == "fx.blurframe"),
        "bare blurred parent must appear in ancestors"
    );
    assert!(
        inlined.diagnostics.iter().any(|d| {
            d.code == "InspectElementUnavailable" && d.node_id.as_deref() == Some("fx.inlined")
        }),
        "expected InspectElementUnavailable naming fx.inlined, got {:?}",
        inlined.diagnostics
    );
    // Outside the sharp outline of the bare blurred frame: no hit.
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            270.0,
            40.0
        ))
        .is_empty()
    );

    // Glass and noise effects have no hit surface of their own.
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            310.0,
            40.0
        ))
        .is_empty()
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            310.0,
            100.0
        ))
        .is_empty()
    );
}

#[test]
fn row_11_hidden_opacity_zero_and_text_icon_box_hits() {
    let src = r##"design "VisibilityAndBoxes" version=1 {
  artboard "Board" id="board" x=0 y=0 w=260 h=120 {
    rect "Hidden" id="v.hidden" x=10 y=10 w=40 h=40 fill=#ef4444 visible=false
    rect "ZeroOpacity" id="v.zero" x=60 y=10 w=40 h=40 fill=#3b82f6 opacity=0
    text "Hi" id="v.text" x=110 y=10 w=80 h=40 size=14 fill=#111827
    icon "check" id="v.icon" x=200 y=10 w=40 h=40 color=#111827
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            30.0,
            30.0
        ))
        .is_empty()
    );
    assert!(
        hit_ids(&inspect_all(
            &engine,
            "scene.akdesign",
            Some("board"),
            80.0,
            30.0
        ))
        .is_empty()
    );

    // Text box hits even in whitespace on the right side of the box.
    let text_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 185.0, 45.0);
    assert_eq!(hit_ids(&text_hit), ["v.text"]);

    // Icon box hits even in corner whitespace of the icon box.
    let icon_hit = inspect_all(&engine, "scene.akdesign", Some("board"), 202.0, 12.0);
    assert_eq!(hit_ids(&icon_hit), ["v.icon"]);

    // Confirm depth=1 works identically for single hit.
    let req = InspectRequest {
        x: 202.0,
        y: 12.0,
        depth: InspectDepth::Front(NonZeroUsize::MIN),
        ..InspectRequest::default()
    };
    let single = engine
        .inspect_at("scene.akdesign", Some("board"), &req)
        .expect("inspect single");
    assert_eq!(hit_ids(&single), ["v.icon"]);
    assert!(!single.has_more);
}
