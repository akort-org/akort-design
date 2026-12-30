use super::super::provenance::{MarkedNode, NodeFacts};
use super::super::record_boolean::test_support::node;
use super::super::{
    BgBlurSpec, DisplayList, DisplayListBuilder, EffectSource, GlassSpec, PaintCmd, PathData,
    PathFillRule, PathId, ProgressiveBlurSpec, ProvenanceId, RecordInputs, ResolvedPaint,
    RoundedOutline, TextureSpec, record_page_display_list,
};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PageMeta, RenderBackend, ResolvedView, RgbaImage, Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::RasterOptions;
use crate::raster::exact::glass::GlassParams;
use crate::raster::frame::{FrameHead, render_frame};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const RULE: PathFillRule = PathFillRule::NonZero;

pub(super) fn record_page(nodes: Vec<NodeRecord>, crop: [f32; 4]) -> DisplayList {
    let root = nodes[0].id.0.clone();
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new(root.as_str())],
        }],
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let resolved = ResolvedView::default();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(16 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let roots = [(OccurrenceId::new(root.as_str()), NodeId::new(root))];
    record_page_display_list(inputs, &roots, crop, None)
        .unwrap()
        .0
}

pub(super) fn render_cpu(list: DisplayList) -> RgbaImage {
    let [x0, y0, x1, y1] = list.crop_bounds;
    let head = FrameHead {
        size: [x1 - x0, y1 - y0],
        background: list.background,
    };
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        ..RasterOptions::default()
    };
    let assets = WorkspaceAssetStore::new();
    render_frame(head, &opts, &assets, || Ok(list), &|| 0)
        .unwrap()
        .image
}

pub(super) fn pixel(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * img.width + x) * 4) as usize;
    img.pixels[idx..idx + 4].try_into().unwrap()
}

pub(super) fn translate(tx: f32, ty: f32) -> Transform2D {
    Transform2D {
        m02: tx,
        m12: ty,
        ..Transform2D::identity()
    }
}

pub(super) fn id_of(list: &DisplayList, name: &str) -> ProvenanceId {
    let idx = list
        .nodes()
        .iter()
        .position(|r| r.occurrence_id.as_str() == name)
        .unwrap();
    ProvenanceId(idx as u32)
}

pub(super) fn rect_node(id: &str, xywh: [f32; 4], color: ColorRgba) -> NodeRecord {
    let mut r = node(id, NodeKind::Rectangle, xywh, &[]);
    r.fills = vec![crate::ir::Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: crate::ir::PaintKind::Solid {
            color,
            token_ref: None,
        },
    }];
    r
}

pub(super) fn frame_node(id: &str, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
    let mut f = node(id, NodeKind::Frame, xywh, children);
    f.clips_content = false;
    f
}

pub(super) fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

pub(super) fn marked(name: &str) -> MarkedNode {
    MarkedNode {
        facts: NodeFacts::new(
            (OccurrenceId::new(name), NodeId::new(name)),
            Transform2D::identity(),
            [40.0, 40.0],
        ),
        details: None,
    }
}

pub(super) fn solid_fill(path: PathId, color: ColorRgba) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

pub(super) fn prog_spec(start_radius: f32, end_radius: f32) -> ProgressiveBlurSpec {
    ProgressiveBlurSpec {
        start_radius,
        end_radius,
        start: [0.0, 0.0],
        end: [40.0, 40.0],
    }
}

pub(super) fn tex_spec(seed: u32) -> TextureSpec {
    TextureSpec {
        transform: Transform2D::identity(),
        node_size: [40.0, 40.0],
        noise_size: [4.0, 4.0],
        radius: 3.0,
        clip_to_shape: true,
        seed,
    }
}

pub(super) fn glass_spec(path: PathId) -> GlassSpec {
    GlassSpec {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        params: GlassParams {
            size: [20.0, 20.0],
            corner_radii: [0.0; 4],
            depth: 4.0,
            refraction: 0.5,
            dispersion: 0.0,
            light: 0.2,
            angle_deg: 45.0,
            frost: 2.0,
            bevel: 1.0,
            reflection: 0.1,
        },
        is_rounded_box: true,
    }
}

pub(super) fn bg_blur_spec(path: PathId, cut: Option<EffectSource>) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 4.0,
        is_rect: true,
        is_in_round_clip: false,
        cut,
        ink: None,
        clip_shadow: None,
    }
}

pub(super) fn push_round(b: &mut DisplayListBuilder, w: f32, h: f32, r: f32) -> PathId {
    let outline = RoundedOutline::new([w, h], CornerRadii::uniform(r), 0.0).unwrap();
    let path = PathData::from_tiny_skia_path(&outline.path().unwrap());
    b.push_rounded_path(path, Some(outline)).unwrap()
}
