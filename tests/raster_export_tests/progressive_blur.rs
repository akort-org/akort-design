use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, GradientStop, NodeId, NodeKind,
    NodeRecord, Paint, PaintKind, PropertyValue, ResolvedView, Transform2D, UnknownEffectRaw,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use std::collections::BTreeMap;

use akort_design::traits::AssetLookup;

struct EmptyAssetStore;
impl AssetLookup for EmptyAssetStore {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn progressive_effect(
    is_bg: bool,
    start_radius: f32,
    end_radius: f32,
    start: [f32; 2],
    end: [f32; 2],
) -> Effect {
    let pt = |[x, y]: [f32; 2]| {
        let mut m = BTreeMap::new();
        m.insert("x".to_owned(), PropertyValue::Float(f64::from(x)));
        m.insert("y".to_owned(), PropertyValue::Float(f64::from(y)));
        PropertyValue::Object(m)
    };
    let mut fields = BTreeMap::new();
    fields.insert(
        "blurOpType".to_owned(),
        PropertyValue::String("PROGRESSIVE".to_owned()),
    );
    fields.insert("radius".to_owned(), PropertyValue::Float(f64::from(end_radius)));
    fields.insert(
        "startRadius".to_owned(),
        PropertyValue::Float(f64::from(start_radius)),
    );
    fields.insert("startOffset".to_owned(), pt(start));
    fields.insert("endOffset".to_owned(), pt(end));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: if is_bg {
                "BACKGROUND_BLUR"
            } else {
                "FOREGROUND_BLUR"
            }
            .to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
    }
}

#[test]
fn progressive_layer_blur_varies_sharpness_along_axis() {
    let mut board = NodeRecord {
        id: NodeId::new("board"),
        kind: NodeKind::Frame,
        name: "board".to_owned(),
        is_artboard: true,
        blend_mode: BlendMode::PassThrough,
        width: 128.0,
        height: 112.0,
        children: vec![NodeId::new("pf")],
        ..NodeRecord::default()
    };
    board.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            token_ref: None,
        },
    });
    let mut pf = NodeRecord {
        id: NodeId::new("pf"),
        kind: NodeKind::Rectangle,
        name: "pf".to_owned(),
        blend_mode: BlendMode::PassThrough,
        width: 112.0,
        height: 96.0,
        ..NodeRecord::default()
    };
    (pf.transform.m02, pf.transform.m12) = (8.0, 8.0);
    pf.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 0.5,
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 0.5,
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    });
    pf.effects
        .push(progressive_effect(false, 0.0, 16.0, [0.5, 0.0], [0.5, 1.0]));

    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(pf.id.clone(), pf);
    let assets = EmptyAssetStore;
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let opts = RasterOptions {
        scale: 1.0,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let out = Rasterizer::new_with_cosmic_shaper(&doc, &ResolvedView::default(), &assets, &shaper, &icons)
        .render_node(&NodeId::new("board"), &opts)
        .unwrap();
    let px = |x: u32, y: u32| -> u8 {
        out.image.pixels[((y * out.image.width + x) * 4) as usize]
    };
    // Edge is at x = 8 + 56 = 64. Near top (y = 12, r ≈ 0.67) the edge must stay crisp.
    assert!(
        px(61, 12) < 10 && px(66, 12) > 245,
        "top edge not sharp: left={}, right={}",
        px(61, 12),
        px(66, 12)
    );
    // Near bottom (y = 92, r ≈ 14) the edge must be strongly blurred.
    assert!(
        px(61, 92) > 40 && px(61, 92) < 150 && px(66, 92) > 100 && px(66, 92) < 220,
        "bottom edge not blurred: left={}, right={}",
        px(61, 92),
        px(66, 92)
    );
}
