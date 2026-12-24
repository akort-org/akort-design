//! What a file says about its images: Figma names each by its SHA-1, in the paint and in `images/`.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};

use crate::assets::{normalize_asset_hash, sha1::Sha1};
use crate::error::{DesignError, DesignResult};
use crate::ir::{AssetStore, PreservedFigData};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::RequestMemoryBudget;

use super::blob_table::rows_of;

/// Bytes of a SHA-1. Figma refuses a whole file in which an image hash has another length.
const HASH_BYTES: usize = 20;
const READ_BYTES: usize = 64 * 1024;
/// Metadata in front of the size of an image rarely comes close.
const HEADER_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WireImage {
    /// The first is the one that new paints use; not a SHA-1 only if the asset itself is missing.
    names: Vec<String>,
    size: Option<[u32; 2]>,
    /// SHA-256 of the reduced image that the file holds beside it.
    thumbnail: Option<String>,
}

/// The images of a document by the SHA-256 that our own files know them by.
#[derive(Debug, Clone, Default)]
pub(super) struct WireImages(BTreeMap<String, WireImage>);

fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
}

fn is_figma_name(name: &str) -> bool {
    name.len() == 2 * HASH_BYTES && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn image_size(header: &[u8]) -> Option<[u32; 2]> {
    let reader = image::ImageReader::new(Cursor::new(header));
    let (width, height) = reader.with_guessed_format().ok()?.into_dimensions().ok()?;
    Some([width, height])
}

/// The SHA-1 of an asset, and its size if it is an image.
fn read_asset(
    assets: &AssetStore,
    sha256: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(String, Option<[u32; 2]>)>> {
    let Some(stream) = assets.open(sha256)? else {
        return Ok(None);
    };
    let held = usize::try_from(stream.byte_len).map_or(HEADER_BYTES, |len| len.min(HEADER_BYTES));
    let _reservation = budget.try_reserve(held + READ_BYTES)?;
    let (mut reader, mut buffer) = (stream.reader, vec![0; READ_BYTES]);
    let (mut hash, mut header) = (Sha1::new(), Vec::with_capacity(held));
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            DesignError::Codec(format!("cannot read asset `{sha256}`: {error}"))
        })?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        let wanted = read.min(held - header.len());
        header.extend_from_slice(&buffer[..wanted]);
    }
    Ok(Some((hash.finish_hex(), image_size(&header))))
}

impl WireImages {
    /// An image that came from a file keeps its names there; every other one gets its SHA-1.
    pub(super) fn collect(
        assets: &AssetStore,
        preserved: Option<&PreservedFigData>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let mut images: BTreeMap<String, WireImage> = BTreeMap::new();
        for (name, sha256) in preserved.iter().flat_map(|p| &p.asset_wire_to_sha256) {
            let image = images.entry(sha256.to_ascii_lowercase()).or_default();
            image.names.push(name.to_ascii_lowercase());
        }
        for sha256 in assets.lazy_sources.keys().chain(assets.blobs.keys()) {
            let key = sha256.to_ascii_lowercase();
            let Some((sha1, size)) = read_asset(assets, sha256, budget)? else {
                continue;
            };
            let image = images.entry(key).or_default();
            image.size = size;
            image.thumbnail = assets.thumbnail_of(sha256).map(str::to_owned);
            // Files that we wrote before used the SHA-256, for which Figma refuses the whole file.
            image.names.retain(|name| is_figma_name(name));
            if image.names.is_empty() {
                image.names.push(sha1);
            }
        }
        Ok(Self(images))
    }

    /// The name of an image whose key in our own files is `sha256`.
    pub(super) fn get(&self, sha256: &str) -> Option<&String> {
        self.0.get(sha256)?.names.first()
    }

    /// Every name that `images/` must hold the asset under.
    pub(super) fn names(&self, sha256: &str) -> &[String] {
        let image = self.0.get(&sha256.to_ascii_lowercase());
        image.map_or(&[], |image| image.names.as_slice())
    }

    /// The fields of a paint that name an image, all of them as Figma writes them.
    pub(super) fn paint_fields(
        &self,
        asset_hash: &str,
    ) -> DesignResult<Vec<(&'static str, KiwiValue)>> {
        let key =
            normalize_asset_hash(asset_hash).unwrap_or_else(|| asset_hash.to_ascii_lowercase());
        let image = self.0.get(&key);
        let hash = wire_hash(self.get(&key).unwrap_or(&key), asset_hash)?;
        let thumbnail = image
            .and_then(|image| self.get(image.thumbnail.as_deref()?))
            .map_or_else(|| Ok(hash.clone()), |name| wire_hash(name, asset_hash))?;
        let named = |hash| {
            object([
                ("hash", KiwiValue::Bytes(hash)),
                ("name", KiwiValue::String(String::new())),
            ])
        };
        let mut fields = vec![
            ("image", named(hash)),
            ("imageThumbnail", named(thumbnail)),
            ("animationFrame", KiwiValue::Uint(0)),
            ("imageShouldColorManage", KiwiValue::Bool(false)),
            ("thumbHash", KiwiValue::Bytes(Vec::new())),
            ("altText", KiwiValue::String(String::new())),
        ];
        if let Some([width, height]) = image.and_then(|image| image.size) {
            fields.push(("originalImageWidth", KiwiValue::Uint(width)));
            fields.push(("originalImageHeight", KiwiValue::Uint(height)));
        }
        Ok(fields)
    }
}

/// Whether a stored node names an image in a way for which Figma refuses the file, as files that we wrote before do.
pub(super) fn names_refused_image(nc: &KiwiValue) -> bool {
    let is_refused = |image: Option<&KiwiValue>| {
        let hash = image.and_then(|image| image.field("hash")?.as_bytes());
        hash.is_some_and(|hash| !hash.is_empty() && hash.len() != HASH_BYTES)
    };
    let rows = rows_of(nc.field("symbolData"), "symbolOverrides");
    std::iter::once(nc)
        .chain(rows)
        .flat_map(|owner| {
            let lists = ["fillPaints", "strokePaints"].into_iter();
            lists.flat_map(move |list| rows_of(Some(owner), list))
        })
        .any(|paint| is_refused(paint.field("image")) || is_refused(paint.field("imageThumbnail")))
}

/// The bytes of an image name, refused here rather than by Figma, which drops the whole file.
pub(super) fn wire_hash(name: &str, asset_hash: &str) -> DesignResult<Vec<u8>> {
    hex::decode(name)
        .ok()
        .filter(|bytes| bytes.len() == HASH_BYTES)
        .ok_or_else(|| {
            DesignError::NotFound(format!(
                "image `{asset_hash}` is not among the assets, so it has no name that Figma accepts"
            ))
        })
}

#[cfg(test)]
impl WireImages {
    pub(super) fn from_names<const N: usize>(names: [(&str, &str); N]) -> Self {
        let named = names.map(|(sha256, name)| {
            let image = WireImage {
                names: vec![name.to_owned()],
                ..WireImage::default()
            };
            (sha256.to_owned(), image)
        });
        Self(BTreeMap::from(named))
    }
}
