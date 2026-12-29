//! CPU vs GPU comparison tests for `DesignEngine::inspect_at` (skips cleanly without a hardware GPU adapter).

#[cfg(feature = "gpu")]
#[test]
fn cpu_and_gpu_report_identical_hits_and_matching_element_pixels() {
    use akort_design::engine::inspect::{InspectDepth, InspectRequest};
    use akort_design::engine::{DesignEngine, ListCacheMode, RenderRequest};
    use akort_design::error::DesignError;
    use akort_design::ir::{RenderBackend, ResolvedRenderBackend};
    use akort_design::raster::gpu::device::GpuContext;

    use crate::{decode_picture, pixel_at, write_akdesign};

    match GpuContext::new_headless_blocking() {
        Ok(ctx) if ctx.is_software_adapter() => {
            eprintln!(
                "skipping gpu inspect test: `{}` is only a software adapter",
                ctx.adapter_info.name
            );
            return;
        }
        Ok(_) => {}
        Err(DesignError::UnsupportedFeature(reason)) => {
            eprintln!("skipping gpu inspect test: {reason}");
            return;
        }
        Err(err) => {
            eprintln!("skipping gpu inspect test: GPU init failed ({err})");
            return;
        }
    }

    let src = r##"design "GpuInspect" version=1 {
  artboard "Board" id="board" x=0 y=0 w=160 h=120 fill=#ffffff {
    frame "Clip" id="clip" x=10 y=10 w=140 h=100 clip=true {
      rect "Back" id="back" x=10 y=10 w=100 h=80 fill=#ef4444
      rect "Front" id="front" x=30 y=20 w=80 h=60 radius=12 fill=#2563eb
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let cpu = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 60.0,
                y: 50.0,
                depth: InspectDepth::All,
                render: RenderRequest {
                    backend: RenderBackend::Cpu,
                    list_cache: ListCacheMode::Off,
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("cpu inspect");

    let gpu = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 60.0,
                y: 50.0,
                depth: InspectDepth::All,
                render: RenderRequest {
                    backend: RenderBackend::Gpu,
                    list_cache: ListCacheMode::Off,
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("gpu inspect");

    assert_eq!(cpu.backend_used, ResolvedRenderBackend::Cpu);
    assert_eq!(gpu.backend_used, ResolvedRenderBackend::Gpu);
    assert_eq!(cpu.pixel, gpu.pixel);
    assert_eq!(cpu.picture_size, gpu.picture_size);
    assert_eq!(cpu.rgba, gpu.rgba);
    assert_eq!(cpu.has_more, gpu.has_more);
    assert_eq!(cpu.hits.len(), gpu.hits.len());

    // Hits do not depend on backend: every structural field matches identically.
    for (c, g) in cpu.hits.iter().zip(gpu.hits.iter()) {
        assert_eq!(c.node_id, g.node_id);
        assert_eq!(c.occurrence_id, g.occurrence_id);
        assert_eq!(c.details, g.details);
        assert_eq!(c.world_bounds, g.world_bounds);
        assert_eq!(c.local_bounds, g.local_bounds);
        assert_eq!(c.world_transform, g.world_transform);
        assert_eq!(c.effective_opacity, g.effective_opacity);
        assert_eq!(c.clips, g.clips);
        assert_eq!(c.instance, g.instance);
        assert_eq!(c.ancestors, g.ancestors);
        let c_elem = c.element.as_ref().expect("cpu element");
        let g_elem = g.element.as_ref().expect("gpu element");
        assert_eq!(c_elem.origin_px, g_elem.origin_px);
        assert_eq!(c_elem.size, g_elem.size);
    }

    let gpu_front = gpu.hits[0].element.as_ref().expect("gpu front element");
    let gpu_front_rgba = decode_picture(gpu_front);
    assert_eq!(
        pixel_at(
            &gpu_front_rgba,
            gpu.pixel[0] - gpu_front.origin_px[0],
            gpu.pixel[1] - gpu_front.origin_px[1],
        ),
        gpu.rgba
    );
}
