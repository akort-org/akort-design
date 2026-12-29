use super::*;
use crate::ir::{AssetSnapshot, AssetStream, AssetStreamSource};

struct Source {
    bytes: Vec<u8>,
    corrupt: bool,
}

struct FailingReader;

impl std::io::Read for FailingReader {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "crc mismatch",
        ))
    }
}

impl AssetStreamSource for Source {
    fn byte_len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn open(&self) -> DesignResult<AssetStream<'_>> {
        let mut stream = AssetStream::from_slice(&self.bytes);
        if self.corrupt {
            stream.reader = Box::new(FailingReader);
        }
        Ok(stream)
    }
}

fn encode(format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(64, 32)
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

fn interlaced_png() -> Vec<u8> {
    let mut png = encode(ImageFormat::Png);
    png[28] = 1;
    let crc = crc32fast::hash(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    png
}

fn jpeg_with_large_metadata() -> Vec<u8> {
    let mut jpeg = encode(ImageFormat::Jpeg);
    let mut segments = Vec::new();
    for _ in 0..3 {
        segments.extend_from_slice(&[0xFF, 0xFE, 0xFF, 0xFF]);
        segments.resize(segments.len() + 0xFFFD, 0);
    }
    jpeg.splice(2..2, segments);
    jpeg
}

fn lazy_store(bytes: Vec<u8>, corrupt: bool) -> AssetStore {
    let mut store = AssetStore::new();
    let source = AssetSourceHandle::new(Source { bytes, corrupt });
    store.insert_lazy("a", source, AssetSnapshot::default());
    store
}

fn check_both(bytes: Vec<u8>, limits: &DesignLimits) -> Option<&'static str> {
    let mut blob = AssetStore::new();
    blob.insert("a", bytes.clone(), AssetSnapshot::default());
    let [blob, lazy] =
        [blob, lazy_store(bytes, false)].map(|store| match enforce_image_limits(&store, limits) {
            Ok(()) => None,
            Err(DesignError::LimitExceeded { limit, .. }) => Some(limit),
            Err(err) => panic!("unexpected error: {err}"),
        });
    assert_eq!(blob, lazy, "blob and lazy assets must agree");
    blob
}

#[test]
fn blob_and_lazy_images_share_edge_and_decoded_limits() {
    let edge = DesignLimits {
        max_image_edge: 63,
        ..DesignLimits::default()
    };
    let decoded = DesignLimits {
        max_image_decoded_bytes: 64 * 32 * 4 - 1,
        ..DesignLimits::default()
    };
    let png = encode(ImageFormat::Png);
    assert_eq!(check_both(png.clone(), &edge), Some("MAX_IMAGE_EDGE"));
    assert_eq!(check_both(png, &decoded), None);
    for bytes in [
        interlaced_png(),
        encode(ImageFormat::Jpeg),
        encode(ImageFormat::WebP),
        jpeg_with_large_metadata(),
    ] {
        assert_eq!(check_both(bytes, &decoded), Some("MAX_IMAGE_DECODED_BYTES"));
    }
}

#[test]
fn lazy_read_errors_are_propagated() {
    let limits = DesignLimits {
        max_image_edge: 63,
        ..DesignLimits::default()
    };
    let store = lazy_store(encode(ImageFormat::Png), true);
    let err = enforce_image_limits(&store, &limits).unwrap_err();
    assert!(matches!(err, DesignError::Io(_)), "{err}");
}
