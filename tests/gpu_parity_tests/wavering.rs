//! CPU vs GPU straight-byte equality and oracle E1-effects verification for wavering strokes.

use std::path::Path;

use akort_design::ir::{
    ColorRgba, CornerRadii, DynamicStroke, EffectKind, NodeKind, NodeRecord, Stroke, StrokeAlign,
    StrokeCap, StrokeJoin, StrokeLook, VectorData, WidthPoint,
};
use akort_design::kiwi::import_fig;
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

use super::{
    Scene, TestAssets, assert_parity, assert_same_bytes, effect, node, require_gpu_or_skip, solid,
};

fn wv_vector(
    id: &str,
    xywh: [f32; 4],
    d: &str,
    weight: f32,
    rgba: [f32; 4],
    dynamic: DynamicStroke,
    stroke_seed: Option<u64>,
) -> NodeRecord {
    let mut rec = node(id, NodeKind::Vector, xywh);
    rec.strokes.push(Stroke {
        paint: solid(rgba),
        weight,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    });
    rec.vector = Some(VectorData {
        path_commands: vec![d.to_owned()],
        ..VectorData::default()
    });
    rec.stroke_look = Some(Box::new(StrokeLook {
        width_points: Vec::new(),
        dynamic: Some(dynamic),
        stroke_seed,
    }));
    rec
}

fn wavering_scene() -> Scene {
    let base = wv_vector(
        "wv_base",
        [20.0, 20.0, 96.0, 48.0],
        "M 0 24 L 96 24",
        2.0,
        [0.05, 0.1, 0.2, 1.0],
        DynamicStroke {
            frequency: 0.3,
            wiggle: 0.8,
            smoothen: 0.5,
        },
        None,
    );
    let mut sharp = wv_vector(
        "wv_sharp",
        [20.0, 76.0, 96.0, 48.0],
        "M 0 24 L 96 24",
        2.0,
        [0.8, 0.15, 0.1, 0.9],
        DynamicStroke {
            frequency: 0.3,
            wiggle: 0.8,
            smoothen: 0.0,
        },
        Some(1),
    );
    sharp.effects.push(effect(EffectKind::DropShadow {
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.45),
        offset_x: 3.0,
        offset_y: 5.0,
        radius: 6.0,
        spread: 0.0,
        show_shadow_behind_node: false,
    }));
    let mut dashed_headed = wv_vector(
        "wv_dash_head",
        [20.0, 140.0, 160.0, 48.0],
        "M 0 24 L 160 24",
        3.0,
        [0.1, 0.5, 0.25, 1.0],
        DynamicStroke {
            frequency: 0.5,
            wiggle: 0.8,
            smoothen: 0.5,
        },
        Some(2),
    );
    dashed_headed.strokes[0].dash_pattern = vec![18.0, 8.0];
    dashed_headed.strokes[0].cap = StrokeCap::TriangleArrow;

    let mut combo = wv_vector(
        "wv_combo",
        [20.0, 200.0, 160.0, 48.0],
        "M 0 24 L 160 24",
        6.0,
        [0.3, 0.1, 0.6, 1.0],
        DynamicStroke {
            frequency: 0.6,
            wiggle: 0.6,
            smoothen: 0.5,
        },
        None,
    );
    combo.stroke_look.as_mut().unwrap().width_points = vec![
        WidthPoint {
            position: 0.0,
            ascent: 0.2,
            descent: 0.2,
            segment: 0,
        },
        WidthPoint {
            position: 1.0,
            ascent: 1.0,
            descent: 1.0,
            segment: 0,
        },
    ];

    let curve = wv_vector(
        "st_wiggle",
        [230.0, 20.0, 96.0, 80.0],
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        3.0,
        [0.0, 0.0, 0.0, 1.0],
        DynamicStroke {
            frequency: 0.3,
            wiggle: 0.8,
            smoothen: 0.5,
        },
        None,
    );

    let mut rect = node("wv_rect", NodeKind::Rectangle, [230.0, 130.0, 90.0, 70.0]);
    rect.corner_radii = CornerRadii::uniform(10.0);
    rect.strokes.push(Stroke {
        paint: solid([0.2, 0.2, 0.8, 0.9]),
        weight: 4.0,
        align: StrokeAlign::Outside,
        cap: StrokeCap::Round,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    });
    rect.stroke_look = Some(Box::new(StrokeLook {
        width_points: Vec::new(),
        dynamic: Some(DynamicStroke {
            frequency: 1.0,
            wiggle: 0.8,
            smoothen: 0.5,
        }),
        stroke_seed: None,
    }));

    Scene::board(
        360.0,
        260.0,
        vec![base, sharp, dashed_headed, combo, curve, rect],
    )
}

#[test]
fn wavering_strokes_match_between_cpu_and_gpu_by_straight_bytes() {
    if !require_gpu_or_skip("wavering_strokes_match_between_cpu_and_gpu_by_straight_bytes") {
        return;
    }
    let mut scene = wavering_scene();
    for scale in [1.0_f32, 2.0] {
        scene.scale = scale;
        let (gpu, cpu) = assert_parity(&format!("wavering_{scale}x"), &scene);
        assert_same_bytes(
            &format!("wavering_{scale}x_straight_bytes"),
            &gpu.image,
            &cpu.image,
        );
    }
}

#[test]
#[ignore = "needs Figma's export in /tmp/figma-oracle/exact-color/oracle/oracle-export-3"]
fn oracle3_e1_effects_wavering_cells_match_research_table_at_1x_to_4x() {
    let fig_path = Path::new("/tmp/figma-oracle/exact-color/oracle/oracle-export-3/source.fig");
    let bytes = std::fs::read(fig_path).expect("read oracle3 source.fig");
    let (doc, _assets) = import_fig(&bytes).expect("import oracle3 source.fig");
    let assets = TestAssets::default();
    let resolved = akort_design::ir::ResolvedView::default();
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver;

    // (node_name, origin_x, origin_y, width, height) matching W5-wave repro_table.py.
    let cells: [(&str, i32, i32, i32, i32); 7] = [
        ("wv-base", 568, 1847, 96, 48),
        ("wv-twin", 680, 1847, 96, 48),
        ("wv-freq6", 792, 1847, 96, 48),
        ("wv-wig4", 904, 1847, 96, 48),
        ("wv-sharp", 1016, 1847, 96, 48),
        ("wv-soft", 1128, 1847, 96, 48),
        ("wv-long", 1240, 1847, 192, 48),
    ];

    let e1_node = doc
        .nodes
        .values()
        .find(|n| n.name == "E1-effects")
        .expect("E1-effects node");
    let (strip_x, strip_y, strip_w, strip_h) = (560_i32, 1838_i32, 880_i32, 66_i32);
    let mut subset = doc.clone();
    let mut wanted_ids = Vec::with_capacity(cells.len());
    for (name, ..) in cells {
        let orig = doc
            .nodes
            .values()
            .find(|n| n.name == name)
            .expect(name)
            .id
            .clone();
        if let Some(child) = subset.nodes.get_mut(&orig) {
            child.transform.m02 -= strip_x as f32;
            child.transform.m12 -= strip_y as f32;
            if let Some(m) = &mut child.matrix {
                m.m02 -= strip_x as f32;
                m.m12 -= strip_y as f32;
            }
        }
        wanted_ids.push(orig);
    }
    if let Some(frame) = subset.nodes.get_mut(&e1_node.id) {
        frame.children = wanted_ids;
        frame.width = strip_w as f32;
        frame.height = strip_h as f32;
    }

    let rasterizer = Rasterizer::new(&subset, &resolved, &assets, &shaper, &icons);
    let has_gpu = require_gpu_or_skip("oracle3_e1_effects_wavering_cells_match_research_table");
    for scale in [1_i32, 2, 3, 4] {
        let png_path = format!(
            "/tmp/figma-oracle/exact-color/oracle/oracle-export-3/png/E1-effects-{scale}x.png"
        );
        let oracle = image::open(&png_path).expect(&png_path).to_rgba8();
        let opts = RasterOptions {
            scale: scale as f32,
            backend: RenderBackend::Cpu,
            budget: RequestMemoryBudget::new(256 * 1024 * 1024),
            ..RasterOptions::default()
        };
        let cpu_out = rasterizer
            .render_node(&e1_node.id, &opts)
            .expect("cpu render E1-effects wavering cells");

        if has_gpu {
            let gpu_opts = RasterOptions {
                backend: RenderBackend::Gpu,
                ..opts.clone()
            };
            let gpu_out = rasterizer
                .render_node(&e1_node.id, &gpu_opts)
                .expect("gpu render E1-effects wavering cells");
            assert_same_bytes(
                &format!("oracle3_wavering_{scale}x"),
                &gpu_out.image,
                &cpu_out.image,
            );
        }

        let rw = cpu_out.image.width as i32;
        for (name, ox, oy, cw, ch) in cells {
            let x0 = (ox - 4) * scale;
            let x1 = (ox + cw + 4) * scale;
            let y0 = oy * scale;
            let y1 = (oy + ch) * scale;
            let mut total = 0usize;
            let mut gt_2 = 0usize;
            let mut gt_2s = 0usize;
            let mut max_diff = 0i32;
            for y in y0..y1 {
                let ry = y - strip_y * scale;
                for x in x0..x1 {
                    let rx = x - strip_x * scale;
                    total += 1;
                    let o = oracle.get_pixel(x as u32, y as u32).0[0] as i32;
                    let idx = ((ry * rw + rx) * 4) as usize;
                    let r = cpu_out.image.pixels[idx] as i32;
                    let d = (o - r).abs();
                    if d > 2 {
                        gt_2 += 1;
                    }
                    if d > 33 {
                        gt_2s += 1;
                    }
                    if d > max_diff {
                        max_diff = d;
                    }
                }
            }
            eprintln!(
                "{name:10} {scale}x: tot={total:6} >2={gt_2:4} >2s={gt_2s:2} max={max_diff:3}"
            );
            assert_eq!(
                gt_2s, 0,
                "{name} @{scale}x: gt_2={gt_2}, gt_2s={gt_2s}, max_diff={max_diff}"
            );
        }
    }
}
