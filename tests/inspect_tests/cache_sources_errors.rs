//! Tests for cache parity (warm/cold/Off/read-only), `.fig` vs `.akdesign` sources, component instances, and refusals.

use std::fs;

use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest};
use akort_design::error::DesignError;

use crate::{
    assert_reports_equal_except_cache, copy_kitchen_sink, hit_ids, write_akdesign, write_file,
};

fn make_split_project_with_component() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let manifest = r##"name = "inspect-split"
color_profile = "Srgb"
pages = ["pages/home.akdesign"]

[rules]
strict_ids = false
forbid_placeholder_names = false
allow_orphan_assets = true
require_tokens = false

[page_root_order]
"pages/home.akdesign" = ["screen"]
"##;
    let components = r##"design "inspect-split" version=1 {
  component "PrimaryButton" id="comp.btn" w=120 h=40 {
    rect "BtnBg" id="comp.btn.bg" x=0 y=0 w=120 h=40 fill=#2563eb radius=8
    text "Go" id="comp.btn.label" x=16 y=10 w=88 h=20 size=14 fill=#ffffff
  }
}
"##;
    let screen = r##"use "components/button.akdesign" as btn

design "inspect-split" version=1 {
  artboard "Screen" id="screen" x=0 y=0 w=240 h=140 fill=#f8fafc {
    frame "Panel" id="screen.panel" x=20 y=20 w=200 h=100 fill=#ffffff {
      instance "HeroCta" id="screen.cta" component="btn::comp.btn" x=20 y=20 w=120 h=40
      rect "PlainBox" id="screen.plain" x=150 y=20 w=30 h=40 fill=#10b981
    }
  }
}
"##;
    let page = r##"use "screens/home.akdesign" as home

design "inspect-split" version=1 {
  page "Home" id="p.home" {
  }
}
"##;
    write_file(dir.path(), "akdesign.toml", manifest.as_bytes());
    write_file(
        dir.path(),
        "components/button.akdesign",
        components.as_bytes(),
    );
    write_file(dir.path(), "screens/home.akdesign", screen.as_bytes());
    write_file(dir.path(), "pages/home.akdesign", page.as_bytes());
    dir
}

#[test]
fn warm_cold_off_and_readonly_for_fig_page_and_node() {
    let dir = copy_kitchen_sink();
    let off_req = InspectRequest {
        x: 10.0,
        y: 10.0,
        depth: InspectDepth::All,
        render: RenderRequest {
            list_cache: ListCacheMode::Off,
            ..RenderRequest::default()
        },
        ..InspectRequest::default()
    };
    let rw_req = InspectRequest {
        x: 10.0,
        y: 10.0,
        depth: InspectDepth::All,
        ..InspectRequest::default()
    };

    for (label, target, max_edge) in [
        ("fig page", None, Some(64)),
        ("fig node", Some("100:7"), None),
    ] {
        let off_req = InspectRequest {
            render: RenderRequest {
                max_edge,
                ..off_req.render.clone()
            },
            ..off_req.clone()
        };
        let rw_req = InspectRequest {
            render: RenderRequest {
                max_edge,
                ..rw_req.render.clone()
            },
            ..rw_req.clone()
        };
        let engine1 = DesignEngine::new(dir.path()).expect("engine1");
        let off = engine1
            .inspect_at("kitchen_sink.fig", target, &off_req)
            .expect("off inspect");
        assert_eq!(off.list_cache, ListCacheStatus::Off);
        for hit in &off.hits {
            assert!(
                hit.details.source.is_none(),
                "{label}: .fig hit {} must have source None",
                hit.node_id
            );
        }

        let cold = engine1
            .inspect_at("kitchen_sink.fig", target, &rw_req)
            .expect("cold inspect");
        assert_eq!(cold.list_cache, ListCacheStatus::Stored);
        assert_reports_equal_except_cache(&off, &cold, &format!("{label} off vs cold"));

        // Brand-new engine hits the cache without loading the .fig document.
        let engine2 = DesignEngine::new(dir.path()).expect("engine2");
        let warm = engine2
            .inspect_at("kitchen_sink.fig", target, &rw_req)
            .expect("warm inspect");
        assert_eq!(warm.list_cache, ListCacheStatus::Hit);
        assert_reports_equal_except_cache(&cold, &warm, &format!("{label} cold vs warm"));
    }

    // Read-only folder on a fresh copy of kitchen_sink.fig.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let ro_dir = copy_kitchen_sink();
        let baseline = DesignEngine::new(ro_dir.path())
            .expect("engine")
            .inspect_at("kitchen_sink.fig", Some("100:7"), &off_req)
            .expect("baseline");

        fs::set_permissions(ro_dir.path(), fs::Permissions::from_mode(0o555)).expect("chmod 555");
        let still_writable = fs::write(ro_dir.path().join(".probe"), b"x").is_ok();
        if still_writable {
            let _ = fs::remove_file(ro_dir.path().join(".probe"));
            fs::set_permissions(ro_dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");
            return;
        }

        let ro_res = DesignEngine::new(ro_dir.path())
            .expect("ro engine")
            .inspect_at("kitchen_sink.fig", Some("100:7"), &rw_req)
            .expect("read-only inspect_at must succeed");
        fs::set_permissions(ro_dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");

        assert_eq!(ro_res.list_cache, ListCacheStatus::Unavailable);
        assert_eq!(ro_res.rgba, baseline.rgba);
        assert_eq!(ro_res.hits, baseline.hits);
        assert_eq!(ro_res.context, baseline.context);
    }
}

#[test]
fn warm_cold_off_and_component_instance_sources_for_akdesign() {
    let dir = make_split_project_with_component();
    let rw_req = InspectRequest {
        x: 60.0,
        y: 60.0,
        depth: InspectDepth::All,
        ..InspectRequest::default()
    };
    let off_req = InspectRequest {
        render: RenderRequest {
            list_cache: ListCacheMode::Off,
            ..RenderRequest::default()
        },
        ..rw_req.clone()
    };

    // Cold first run on page (compiles .fig: artifact.cache_hit == false).
    let engine1 = DesignEngine::new(dir.path()).expect("engine1");
    let cold_page = engine1
        .inspect_at("pages/home.akdesign", None, &rw_req)
        .expect("cold akdesign page");
    assert_eq!(cold_page.list_cache, ListCacheStatus::Stored);
    assert!(!cold_page.artifact.cache_hit);

    // Warm run from brand-new engine (artifact.cache_hit == true, otherwise equal to cold).
    let engine2 = DesignEngine::new(dir.path()).expect("engine2");
    let warm_page = engine2
        .inspect_at("pages/home.akdesign", None, &rw_req)
        .expect("warm akdesign page");
    assert_eq!(warm_page.list_cache, ListCacheStatus::Hit);
    assert!(warm_page.artifact.cache_hit);
    assert_reports_equal_except_cache(&cold_page, &warm_page, "akdesign page cold vs warm");

    // Off run matches warm except list_cache.
    let off_page = engine2
        .inspect_at("pages/home.akdesign", None, &off_req)
        .expect("off akdesign page");
    assert_eq!(off_page.list_cache, ListCacheStatus::Off);
    assert_reports_equal_except_cache(&warm_page, &off_page, "akdesign page warm vs off");

    // Verify component instance metadata and source span pointing at the component definition.
    let bg_hit = warm_page
        .hits
        .iter()
        .find(|h| h.node_id.as_str() == "comp.btn.bg")
        .expect("expected hit on comp.btn.bg inside instance");
    let inst = bg_hit
        .instance
        .as_ref()
        .expect("hit inside instance must report InstanceOrigin");
    assert_eq!(
        inst.occurrence_id.as_str(),
        "screen/screen.panel/screen.cta"
    );
    let comp = inst
        .component
        .as_ref()
        .expect("InstanceOrigin must report ComponentRef");
    assert_eq!(comp.id.as_str(), "comp.btn");
    assert_eq!(comp.name, "PrimaryButton");

    let src_span = bg_hit
        .details
        .source
        .as_ref()
        .expect("hit in .akdesign must have source span");
    assert_eq!(src_span.file, "components/button.akdesign");
    assert_eq!(
        src_span.line, 3,
        "comp.btn.bg is on line 3 of button.akdesign"
    );
    assert!(src_span.col > 0);

    // Plain node in screens/home.akdesign has source in screens/home.akdesign and instance None.
    let plain_req = InspectRequest {
        x: 185.0,
        y: 60.0,
        depth: InspectDepth::All,
        ..InspectRequest::default()
    };
    let plain_rep = engine2
        .inspect_at("pages/home.akdesign", None, &plain_req)
        .expect("plain hit");
    assert_eq!(hit_ids(&plain_rep)[0], "screen.plain");
    assert!(plain_rep.hits[0].instance.is_none());
    let plain_span = plain_rep.hits[0]
        .details
        .source
        .as_ref()
        .expect("plain node source span");
    assert_eq!(plain_span.file, "screens/home.akdesign");
    assert!(plain_span.line > 0 && plain_span.col > 0);

    // Nested node target (`screen.panel`) works cold, warm, and Off with matching reports.
    let node_req = InspectRequest {
        x: 40.0,
        y: 40.0,
        depth: InspectDepth::All,
        ..InspectRequest::default()
    };
    let node_cold = engine1
        .inspect_at("pages/home.akdesign", Some("screen.panel"), &node_req)
        .expect("node cold");
    assert_eq!(node_cold.list_cache, ListCacheStatus::Stored);
    let node_warm = DesignEngine::new(dir.path())
        .expect("engine3")
        .inspect_at("pages/home.akdesign", Some("screen.panel"), &node_req)
        .expect("node warm");
    assert_eq!(node_warm.list_cache, ListCacheStatus::Hit);
    assert_reports_equal_except_cache(&node_cold, &node_warm, "akdesign node cold vs warm");

    // Read-only folder on pre-compiled `.akdesign` (with display-list cache removed) still inspects in memory.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let dl_dir = dir.path().join(".akort/design-cache/dl");
        if dl_dir.exists() {
            fs::remove_dir_all(&dl_dir).expect("remove dl cache");
        }
        let cache_dir = dir.path().join(".akort/design-cache");
        fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o555)).expect("chmod cache");
        let still_writable = fs::write(cache_dir.join(".probe"), b"x").is_ok();
        if still_writable {
            let _ = fs::remove_file(cache_dir.join(".probe"));
            fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o755))
                .expect("restore cache");
            return;
        }
        let ro_ak = DesignEngine::new(dir.path())
            .expect("ro akdesign engine")
            .inspect_at("pages/home.akdesign", Some("screen.panel"), &node_req)
            .expect("read-only akdesign inspect_at must succeed");
        fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o755)).expect("restore cache");
        assert_eq!(ro_ak.list_cache, ListCacheStatus::Unavailable);
        assert_eq!(ro_ak.rgba, node_warm.rgba);
        assert_eq!(ro_ak.hits, node_warm.hits);
        assert_eq!(ro_ak.context, node_warm.context);
    }
}

#[test]
fn refusals_for_invalid_points_and_codec_depth_limit() {
    let dir = write_akdesign(
        r##"design "Bounds" version=1 {
  artboard "Board" id="board" x=0 y=0 w=80 h=40 fill=#ffffff {
    rect "Box" id="box" x=10 y=10 w=20 h=20 fill=#2563eb
  }
}
"##,
    );
    let engine = DesignEngine::new(dir.path()).expect("engine");

    for (x, y) in [
        (-1.0, 10.0),
        (10.0, -0.5),
        (80.0, 10.0),
        (10.0, 40.0),
        (f32::NAN, 10.0),
        (10.0, f32::INFINITY),
        (f32::NEG_INFINITY, 10.0),
    ] {
        let err = engine
            .inspect_at(
                "scene.akdesign",
                Some("board"),
                &InspectRequest {
                    x,
                    y,
                    ..InspectRequest::default()
                },
            )
            .expect_err("invalid point must fail");
        assert!(
            matches!(err, DesignError::InvalidParams(_)),
            "expected InvalidParams for ({x}, {y}), got {err:?}"
        );
        assert!(
            err.to_string().contains("80x40"),
            "error must name picture size 80x40: {err}"
        );
    }

    // 62 nested blurred layers with normal blending exceed codec MAX_REPLAY_DEPTH (60).
    let mut deep = String::from(
        "design \"TooDeep\" version=1 {\n  artboard \"Board\" id=\"board\" x=0 y=0 w=4 h=4 {\n",
    );
    for i in 0..62 {
        deep.push_str(&format!(
            "    frame \"L{i}\" id=\"l.{i}\" x=0 y=0 w=4 h=4 blend=normal {{\n      blur 1\n"
        ));
    }
    deep.push_str("    rect \"Core\" id=\"core\" x=0 y=0 w=4 h=4 fill=#ef4444\n");
    for _ in 0..62 {
        deep.push_str("    }\n");
    }
    deep.push_str("  }\n}\n");

    let deep_dir = write_akdesign(&deep);
    let deep_path = deep_dir.path().to_path_buf();
    let err = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let deep_engine = DesignEngine::new(&deep_path).expect("deep engine");
            deep_engine
                .inspect_at(
                    "scene.akdesign",
                    Some("board"),
                    &InspectRequest {
                        x: 2.0,
                        y: 2.0,
                        ..InspectRequest::default()
                    },
                )
                .expect_err("over-deep display list must be refused")
        })
        .expect("spawn deep test thread")
        .join()
        .expect("join deep test thread");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_REPLAY_DEPTH",
                ..
            }
        ),
        "expected LimitExceeded(MAX_REPLAY_DEPTH), got {err:?}"
    );
}
