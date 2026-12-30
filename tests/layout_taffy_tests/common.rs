use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, FontFaceData, LineHeight, NodeId, NodeKind, NodeRecord,
    PageMeta, Paint, PaintKind, ShapedText, Stroke, StrokeAlign, TextAutoResize, TextData,
    TextMetrics, Transform2D,
};
use akort_design::traits::TextShaper;

pub(crate) struct MockTextShaper;

impl TextShaper for MockTextShaper {
    fn measure_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        let font_size = text.default_style.font_size.max(1.0);
        let char_w = font_size * 0.6;
        let line_h = match text.default_style.line_height {
            LineHeight::Pixels(px) => px.max(1.0),
            LineHeight::Percent(pct) => (font_size * (pct / 100.0)).max(1.0),
            LineHeight::Auto => font_size * 1.2,
        };

        let mut max_line_w = 0.0_f32;
        let mut total_lines = 0_usize;

        for paragraph in text.content.split('\n') {
            if let Some(limit) = max_width {
                let mut current_w = 0.0_f32;
                let mut has_word = false;
                for word in paragraph.split_whitespace() {
                    has_word = true;
                    let word_w = word.chars().count() as f32 * char_w;
                    if current_w == 0.0 {
                        current_w = word_w;
                    } else if current_w + char_w + word_w <= limit + 1e-4 {
                        current_w += char_w + word_w;
                    } else {
                        max_line_w = max_line_w.max(current_w);
                        total_lines += 1;
                        current_w = word_w;
                    }
                }
                if has_word {
                    max_line_w = max_line_w.max(current_w);
                }
                total_lines += 1;
            } else {
                let para_w = paragraph.chars().count() as f32 * char_w;
                max_line_w = max_line_w.max(para_w);
                total_lines += 1;
            }
        }

        let line_count = total_lines.max(1);
        let mut height = line_count as f32 * line_h;
        if text.auto_resize == TextAutoResize::Truncate
            && let Some(mh) = max_height
        {
            height = height.min(mh.max(0.0));
        }

        Ok(TextMetrics {
            width: max_line_w,
            height,
            baseline: font_size * 0.8,
            line_count,
        })
    }

    fn shape_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        let metrics = self.measure_text(text, max_width, max_height)?;
        Ok(ShapedText {
            metrics,
            runs: Vec::new(),
            truncated: false,
            cut: None,
            diagnostics: Vec::new(),
            budget_guard: akort_design::limits::ReservationHandle::default(),
        })
    }

    fn font_face(&self, _face_id: &str) -> Option<FontFaceData> {
        None
    }

    fn available_fonts(&self) -> Vec<String> {
        vec!["Inter".to_owned()]
    }
}

pub(crate) struct FailingTextShaper;

impl TextShaper for FailingTextShaper {
    fn measure_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        Err(DesignError::Layout("mock text shaper failure".to_owned()))
    }

    fn shape_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        Err(DesignError::Layout("mock text shaper failure".to_owned()))
    }

    fn font_face(&self, _face_id: &str) -> Option<FontFaceData> {
        None
    }

    fn available_fonts(&self) -> Vec<String> {
        Vec::new()
    }
}

pub(crate) fn assert_approx(actual: f32, expected: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= 1e-3,
        "{label}: expected {expected}, got {actual}"
    );
}

pub(crate) fn make_doc(root_children: Vec<&str>, nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let mut node_map = BTreeMap::new();
    for node in nodes {
        node_map.insert(node.id.clone(), node);
    }
    AkDesignDocument {
        name: "test-doc".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: root_children.into_iter().map(NodeId::new).collect(),
        }],
        nodes: node_map,
        ..Default::default()
    }
}

pub(crate) fn make_frame(
    id: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    children: Vec<&str>,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Frame,
        transform: Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        },
        width: w,
        height: h,
        children: children.into_iter().map(NodeId::new).collect(),
        ..Default::default()
    }
}

pub(crate) fn make_rect(id: &str, x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Rectangle,
        transform: Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        },
        width: w,
        height: h,
        ..Default::default()
    }
}

pub(crate) fn visible_stroke(weight: f32, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                token_ref: None,
            },
        },
        weight,
        align,
        ..Default::default()
    }
}
