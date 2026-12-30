//! Fractional artboards round up to Figma's export size, identically in PNG and SVG.

use std::io::{Error, ErrorKind, Read};

use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, AssetStream, BlendMode, ImageScaleMode, NodeId, NodeKind, PageMeta, Paint,
    PaintKind, ResolvedView,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg, export_svg_with_assets};
use akort_design::traits::AssetLookup;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, make_solid_png, solid_paint,
};

const CASES: [(f32, u32); 7] = [
    (546.17, 547),
    (561.06, 562),
    (546.5, 547),
    (1_440.000_02_f64 as f32, 1440),
    (1_440.000_1, 1440),
    (1440.0, 1440),
    (0.25, 1),
];

fn artboard_doc(w: f32, h: f32) -> AkDesignDocument {
    let mut doc = AkDesignDocument::default();
    let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, w, h);
    board.is_artboard = true;
    board.clips_content = true;
    board.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    doc.nodes.insert(board.id.clone(), board);
    doc.pages.push(PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("board")],
    });
    doc
}

fn png_size(doc: &AkDesignDocument, target: &str, opts: &RasterOptions) -> (u32, u32) {
    let out = Rasterizer::new(
        doc,
        &ResolvedView::default(),
        &MockAssets::new(),
        &MockTextShaper::new(),
        &MockIcons,
    )
    .render_node(&NodeId::new(target), opts)
    .expect("render png");
    let ihdr = |at: usize| u32::from_be_bytes(out.png_bytes[at..at + 4].try_into().unwrap());
    assert_eq!((ihdr(16), ihdr(20)), (out.image.width, out.image.height));
    (out.image.width, out.image.height)
}

fn svg_of(doc: &AkDesignDocument, target: &str) -> String {
    export_svg(
        doc,
        &NodeId::new(target),
        &ResolvedView::default(),
        &MockTextShaper::new(),
        &MockIcons,
    )
    .expect("export svg")
}

#[test]
fn fractional_artboards_ceil_identically_in_png_and_svg() {
    for (size, px) in CASES {
        for (w, h, expected) in [(size, 40.0, (px, 40)), (40.0, size, (40, px))] {
            let doc = artboard_doc(w, h);
            for target in ["board", "page"] {
                let label = format!("{target} {w}x{h}");
                let png = png_size(&doc, target, &RasterOptions::default());
                assert_eq!(png, expected, "png {label}");

                let (ew, eh) = expected;
                let header = format!(
                    r#"<svg height="{eh}" viewBox="0 0 {ew} {eh}" width="{ew}" xmlns="http://www.w3.org/2000/svg">"#
                );
                let svg = svg_of(&doc, target);
                assert!(svg.starts_with(&header), "svg {label}: {svg}");
            }
        }
    }
}

#[test]
fn scaled_and_edge_capped_surfaces_ceil_after_scaling() {
    let doc = artboard_doc(546.17, 561.06);
    let scaled = RasterOptions {
        scale: 2.0,
        ..RasterOptions::default()
    };
    assert_eq!(png_size(&doc, "board", &scaled), (1093, 1123));
    for max_edge in [97, 256, 333] {
        let capped = RasterOptions {
            max_edge: Some(max_edge),
            ..RasterOptions::default()
        };
        assert_eq!(png_size(&doc, "board", &capped).1, max_edge);
    }
}

struct StreamedAsset {
    bytes: Vec<u8>,
    declared_len: u64,
    fail_at_eof: bool,
}

struct FailAtEof<'a>(&'a [u8]);

impl Read for FailAtEof<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.0.is_empty() && !buf.is_empty() {
            return Err(Error::new(ErrorKind::InvalidData, "crc mismatch"));
        }
        self.0.read(buf)
    }
}

impl AssetLookup for StreamedAsset {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }

    fn open_asset(&self, _: &str) -> DesignResult<Option<AssetStream<'_>>> {
        let mut stream = AssetStream::from_slice(&self.bytes);
        stream.byte_len = self.declared_len;
        if self.fail_at_eof {
            stream.reader = Box::new(FailAtEof(&self.bytes));
        }
        Ok(Some(stream))
    }
}

fn export_image_board(assets: &dyn AssetLookup) -> DesignResult<String> {
    let mut doc = artboard_doc(16.0, 16.0);
    let board = doc.nodes.get_mut(&NodeId::new("board")).unwrap();
    board.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "streamed".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    }];
    export_svg_with_assets(
        &doc,
        &NodeId::new("board"),
        &ResolvedView::default(),
        assets,
        &MockTextShaper::new(),
        &MockIcons,
    )
}

#[test]
fn svg_export_embeds_streamed_images_and_propagates_read_errors() {
    let bytes = make_solid_png(4, 4, [20, 160, 220, 255]);
    let len = bytes.len() as u64;
    let mut asset = StreamedAsset {
        bytes,
        declared_len: len,
        fail_at_eof: false,
    };
    let svg = export_image_board(&asset).expect("streamed image export");
    let mut in_memory = MockAssets::new();
    in_memory.insert("streamed", asset.bytes.clone());
    assert!(svg.contains("data:image/png;base64,"), "{svg}");
    assert_eq!(svg, export_image_board(&in_memory).expect("blob export"));

    for wrong_len in [len - 1, len + 1] {
        asset.declared_len = wrong_len;
        let err = export_image_board(&asset).expect_err("length mismatch must fail");
        assert!(matches!(err, DesignError::Codec(_)), "{err}");
    }

    asset.declared_len = len;
    asset.fail_at_eof = true;
    let err = export_image_board(&asset).expect_err("checksum failure must fail");
    assert!(matches!(err, DesignError::Io(_)), "{err}");
}
