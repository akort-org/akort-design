//! Color emoji rendering.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use cosmic_text::fontdb::{Database, FaceInfo, ID, Source, Weight};
use cosmic_text::harfrust::{BufferFlags, UnicodeBuffer};
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    bitmap::{BitmapData, BitmapGlyph},
    color::ColorGlyphFormat,
    instance::Size,
    raw::TableProvider,
};
use cosmic_text::{CacheKey, CacheKeyFlags, Font, FontSystem, SwashCache, SwashContent};
use sha2::{Digest as _, Sha256};

use crate::assets::png_budget::decode_png_stream;
use crate::error::{DesignError, DesignResult};
use crate::ir::AssetStream;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::InlineImage;

/// Figma's own preference: its default emoji set is Apple's, then Noto.
const PREFERRED_FAMILIES: [&str; 2] = ["Apple Color Emoji", "Noto Color Emoji"];
const VARIATION_SELECTOR_16: char = '\u{FE0F}';

#[derive(Debug)]
pub(crate) enum EmojiRaster {
    /// The reservation covers the pixels of `image`.
    Image {
        image: InlineImage,
        _reservation: MemoryReservation,
    },
    /// Why no installed font can draw the sequence.
    Unavailable(String),
}

type SharedFontData = Arc<dyn AsRef<[u8]> + Sync + Send>;

fn emoji_fonts() -> DesignResult<MutexGuard<'static, EmojiFonts>> {
    static FONTS: OnceLock<Mutex<EmojiFonts>> = OnceLock::new();
    FONTS
        .get_or_init(|| Mutex::new(EmojiFonts::from_database(&installed_fonts())))
        .lock()
        .map_err(|_| DesignError::Internal("emoji font mutex poisoned".to_owned()))
}

/// Content digest of the ordered color emoji faces and unreadable installed font faces.
pub(crate) fn installed_emoji_fingerprint() -> DesignResult<String> {
    Ok(emoji_fonts()?.fingerprint.clone())
}

/// Draws one emoji sequence for a box `target_px` pixels wide; running out of budget is an error.
pub(crate) fn rasterize_emoji(
    code_points: &[u32],
    target_px: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<EmojiRaster> {
    emoji_fonts()?.rasterize(code_points, target_px, budget)
}

#[cfg(not(target_arch = "wasm32"))]
fn installed_fonts() -> Database {
    let mut db = Database::new();
    db.load_system_fonts();
    if let Some(dirs) = std::env::var_os("OPENPENCIL_FONT_DIRS") {
        for dir in std::env::split_paths(&dirs) {
            db.load_fonts_dir(dir);
        }
    }
    db
}

#[cfg(target_arch = "wasm32")]
fn installed_fonts() -> Database {
    Database::new()
}

struct CachedBytes {
    bytes: SharedFontData,
    digest: [u8; 32],
    len: usize,
}

struct LoadedColorFace<'a> {
    info: &'a FaceInfo,
    bytes: SharedFontData,
    digest: [u8; 32],
    len: usize,
}

struct UnreadableFace {
    family: String,
    index: u32,
    reason: String,
}

fn unreadable_reason(info: &FaceInfo) -> String {
    match &info.source {
        Source::File(path) => match std::fs::File::open(path) {
            Ok(_) => match std::fs::metadata(path) {
                Ok(meta) if meta.is_dir() => "face source is a directory".to_owned(),
                Ok(_) => "face data could not be read".to_owned(),
                Err(err) => err.to_string(),
            },
            Err(err) => err.to_string(),
        },
        _ => "face data could not be read".to_owned(),
    }
}

fn load_owned_file(path: &Path) -> Result<CachedBytes, String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    let len = bytes.len();
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    Ok(CachedBytes {
        bytes: Arc::new(bytes),
        digest,
        len,
    })
}

/// Color faces in order of preference.
struct EmojiFonts {
    faces: Vec<EmojiFace>,
    fingerprint: String,
    swash: SwashCache,
}

impl EmojiFonts {
    fn from_database(db: &Database) -> Self {
        let mut color_faces: Vec<LoadedColorFace<'_>> = Vec::new();
        let mut unreadable: Vec<UnreadableFace> = Vec::new();
        let mut file_cache: HashMap<&Path, Result<CachedBytes, String>> = HashMap::new();
        let mut shared_cache: HashMap<&Path, CachedBytes> = HashMap::new();
        let mut binary_digests: HashMap<(usize, usize), [u8; 32]> = HashMap::new();

        for info in db.faces() {
            match db.with_face_data(info.id, has_color_glyphs) {
                Some(false) => continue,
                None => {
                    unreadable.push(UnreadableFace {
                        family: family_name(info).to_owned(),
                        index: info.index,
                        reason: unreadable_reason(info),
                    });
                    continue;
                }
                Some(true) => {}
            }

            match &info.source {
                Source::File(path) => {
                    let entry = file_cache
                        .entry(path.as_path())
                        .or_insert_with(|| load_owned_file(path));
                    match entry {
                        Ok(cached) => {
                            if has_color_glyphs((*cached.bytes).as_ref(), info.index) {
                                color_faces.push(LoadedColorFace {
                                    info,
                                    bytes: Arc::clone(&cached.bytes),
                                    digest: cached.digest,
                                    len: cached.len,
                                });
                            }
                        }
                        Err(reason) => {
                            unreadable.push(UnreadableFace {
                                family: family_name(info).to_owned(),
                                index: info.index,
                                reason: reason.clone(),
                            });
                        }
                    }
                }
                Source::Binary(data) => {
                    let slice = (**data).as_ref();
                    let len = slice.len();
                    let key = (slice.as_ptr() as usize, len);
                    let digest = *binary_digests
                        .entry(key)
                        .or_insert_with(|| Sha256::digest(slice).into());
                    color_faces.push(LoadedColorFace {
                        info,
                        bytes: Arc::clone(data),
                        digest,
                        len,
                    });
                }
                Source::SharedFile(path, data) => {
                    let cached = shared_cache.entry(path.as_path()).or_insert_with(|| {
                        let bytes = (**data).as_ref().to_vec();
                        let len = bytes.len();
                        let digest: [u8; 32] = Sha256::digest(&bytes).into();
                        CachedBytes {
                            bytes: Arc::new(bytes),
                            digest,
                            len,
                        }
                    });
                    if has_color_glyphs((*cached.bytes).as_ref(), info.index) {
                        color_faces.push(LoadedColorFace {
                            info,
                            bytes: Arc::clone(&cached.bytes),
                            digest: cached.digest,
                            len: cached.len,
                        });
                    }
                }
            }
        }

        color_faces.sort_by(|a, b| compare_faces(a.info, b.info));
        unreadable.sort_by(|a, b| {
            a.family
                .cmp(&b.family)
                .then_with(|| a.index.cmp(&b.index))
                .then_with(|| a.reason.cmp(&b.reason))
        });
        let fingerprint = compute_emoji_fingerprint(&color_faces, &unreadable);
        Self {
            faces: color_faces
                .into_iter()
                .map(|face| EmojiFace::new(face.info, face.bytes))
                .collect(),
            fingerprint,
            swash: SwashCache::new(),
        }
    }

    fn rasterize(
        &mut self,
        code_points: &[u32],
        target_px: f32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<EmojiRaster> {
        let unavailable = |reason: &str| Ok(EmojiRaster::Unavailable(reason.to_owned()));
        let text: Option<String> = code_points.iter().copied().map(char::from_u32).collect();
        let Some(text) = text else {
            return unavailable("the sequence holds an invalid Unicode scalar value");
        };
        if self.faces.is_empty() {
            return unavailable("no color emoji font is installed");
        }
        let mut reasons = Vec::with_capacity(self.faces.len());
        for face in &mut self.faces {
            match face.rasterize(&mut self.swash, &text, target_px, budget)? {
                Ok(mut pixels) => {
                    pixels.trim_side_padding();
                    return pixels.reduced_for(target_px)?.into_raster();
                }
                Err(reason) => reasons.push(format!("{}: {reason}", face.family)),
            }
        }
        Ok(EmojiRaster::Unavailable(reasons.join("; ")))
    }
}

fn compute_emoji_fingerprint(
    faces: &[LoadedColorFace<'_>],
    unreadable: &[UnreadableFace],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"emoji_fonts:v1\0");
    hasher.update((faces.len() as u64).to_le_bytes());
    for face in faces {
        hasher.update(b"face\0");
        let family = family_name(face.info).as_bytes();
        hasher.update((family.len() as u64).to_le_bytes());
        hasher.update(family);
        hasher.update(face.info.index.to_le_bytes());
        hasher.update(face.info.weight.0.to_le_bytes());
        hasher.update((face.len as u64).to_le_bytes());
        hasher.update(face.digest);
    }
    hasher.update((unreadable.len() as u64).to_le_bytes());
    for face in unreadable {
        hasher.update(b"unreadable\0");
        let family = face.family.as_bytes();
        hasher.update((family.len() as u64).to_le_bytes());
        hasher.update(family);
        hasher.update(face.index.to_le_bytes());
        let reason = face.reason.as_bytes();
        hasher.update((reason.len() as u64).to_le_bytes());
        hasher.update(reason);
    }
    hex::encode(hasher.finalize())
}

fn has_color_glyphs(data: &[u8], index: u32) -> bool {
    FontRef::from_index(data, index).is_ok_and(|font| {
        let has = |tag| font.table_data(Tag::new(tag)).is_some();
        has(b"sbix") || (has(b"CBDT") && has(b"CBLC")) || (has(b"COLR") && has(b"CPAL"))
    })
}

fn family_name(face: &FaceInfo) -> &str {
    let family = face.families.first().map(|(name, _)| name.as_str());
    family.unwrap_or(&face.post_script_name)
}

fn compare_faces(a: &FaceInfo, b: &FaceInfo) -> Ordering {
    let rank = |face: &FaceInfo| {
        let preferred = PREFERRED_FAMILIES
            .iter()
            .position(|name| face.families.iter().any(|(family, _)| family == name));
        preferred.unwrap_or(PREFERRED_FAMILIES.len())
    };
    rank(a)
        .cmp(&rank(b))
        .then_with(|| family_name(a).cmp(family_name(b)))
        .then_with(|| a.index.cmp(&b.index))
}

/// One face alone in its font system, so shaping can never borrow glyphs from another font.
struct EmojiFace {
    family: String,
    id: ID,
    index: u32,
    weight: Weight,
    system: FontSystem,
}

impl EmojiFace {
    fn new(info: &FaceInfo, bytes: SharedFontData) -> Self {
        let mut face_info = info.clone();
        face_info.source = Source::Binary(bytes);
        let mut db = Database::new();
        let id = db.push_face_info(face_info);
        Self {
            family: family_name(info).to_owned(),
            id,
            index: info.index,
            weight: info.weight,
            system: FontSystem::new_with_locale_and_db("en-US".to_owned(), db),
        }
    }

    /// The inner error says why this face cannot draw `text`.
    fn rasterize(
        &mut self,
        swash: &mut SwashCache,
        text: &str,
        target_px: f32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Result<EmojiPixels, String>> {
        let unavailable = |reason: &str| Ok(Err(reason.to_owned()));
        let Some(shaped) = self.system.get_font(self.id, self.weight) else {
            return unavailable("the font could not be loaded");
        };
        let Ok(font) = FontRef::from_index(shaped.data(), self.index) else {
            return unavailable("the font could not be parsed");
        };
        let Some(glyph_id) = single_glyph(&shaped, text) else {
            return unavailable("the font has no single glyph for the sequence");
        };
        if let Some(bitmap) = largest_bitmap(&font, GlyphId::from(glyph_id)) {
            return decode_bitmap(&bitmap.data, [bitmap.width, bitmap.height], budget);
        }
        // swash only renders COLRv0 layers and would draw a COLRv1 glyph as a plain outline.
        if font
            .color_glyphs()
            .get_with_format(GlyphId::from(glyph_id), ColorGlyphFormat::ColrV0)
            .is_none()
        {
            return unavailable("the glyph has neither a color bitmap nor COLRv0 layers");
        }
        self.render_layers(swash, glyph_id, target_px, budget)
    }

    fn render_layers(
        &mut self,
        swash: &mut SwashCache,
        glyph_id: u16,
        target_px: f32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Result<EmojiPixels, String>> {
        let ppem = (2.0 * target_px).ceil().clamp(16.0, 1024.0);
        // The glyph's extent is unknown until it is drawn, so charge two em squares up front.
        let em_px = ppem as usize;
        let mut reservation = budget.try_reserve(8 * em_px * em_px)?;
        let (key, ..) = CacheKey::new(
            self.id,
            glyph_id,
            ppem,
            (0.0, 0.0),
            self.weight,
            CacheKeyFlags::DISABLE_HINTING,
        );
        let image = swash
            .get_image_uncached(&mut self.system, key)
            .filter(|image| image.content == SwashContent::Color);
        let Some(image) = image else {
            return Ok(Err("the color layers could not be rendered".to_owned()));
        };
        let (width, height) = (image.placement.width, image.placement.height);
        if rgba_len([width, height]) != Some(image.data.len()) {
            return Ok(Err("the color layers are empty".to_owned()));
        }
        reservation.resize(image.data.capacity())?;
        // swash composites the layers onto transparency, which leaves premultiplied RGBA.
        Ok(Ok(EmojiPixels {
            width,
            height,
            rgba: image.data,
            reservation,
        }))
    }
}

/// Several glyphs mean that the font only knows the parts of the sequence, which is another picture.
fn single_glyph(font: &Font, text: &str) -> Option<u16> {
    let shape = |text: &str| {
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        buffer.guess_segment_properties();
        let shaped = font.shaper().shape(buffer, &[]);
        match shaped.glyph_infos() {
            [only] if only.glyph_id != 0 => u16::try_from(only.glyph_id).ok(),
            _ => None,
        }
    };
    shape(text).or_else(|| {
        text.contains(VARIATION_SELECTOR_16)
            .then(|| text.replace(VARIATION_SELECTOR_16, ""))
            .and_then(|stripped| shape(&stripped))
    })
}

fn largest_bitmap<'a>(font: &FontRef<'a>, glyph_id: GlyphId) -> Option<BitmapGlyph<'a>> {
    let strikes = font.bitmap_strikes();
    // An unscaled size asks for the largest strike.
    let find = |glyph_id| strikes.glyph_for_size(Size::unscaled(), glyph_id);
    find(glyph_id).or_else(|| find(sbix_duplicate(font, glyph_id)?))
}

/// The glyph whose bitmap an sbix `dupe` record points to, which skrifa does not follow.
fn sbix_duplicate(font: &FontRef<'_>, glyph_id: GlyphId) -> Option<GlyphId> {
    let strikes = font.sbix().ok()?.strikes();
    strikes.iter().filter_map(Result::ok).find_map(|strike| {
        let glyph = strike.glyph_data(glyph_id).ok()??;
        let target = glyph.data().first_chunk::<2>()?;
        (glyph.graphic_type() == Tag::new(b"dupe"))
            .then(|| GlyphId::from(u16::from_be_bytes(*target)))
    })
}

fn decode_bitmap(
    data: &BitmapData<'_>,
    [width, height]: [u32; 2],
    budget: &RequestMemoryBudget,
) -> DesignResult<Result<EmojiPixels, String>> {
    match data {
        BitmapData::Png(png) => {
            let stream = AssetStream::from_slice(png);
            match decode_png_stream(stream, &DesignLimits::default(), budget) {
                Ok(png) => Ok(Ok(EmojiPixels {
                    width: png.width,
                    height: png.height,
                    rgba: png.pixels,
                    reservation: png.reservation,
                })),
                Err(DesignError::Validation(reason) | DesignError::UnsupportedFeature(reason)) => {
                    Ok(Err(reason))
                }
                Err(err) => Err(err),
            }
        }
        BitmapData::Bgra(bgra) => {
            let bgra = rgba_len([width, height]).and_then(|len| bgra.get(..len));
            let Some(bgra) = bgra else {
                return Ok(Err(format!(
                    "the {width}x{height} color bitmap is empty or cut short"
                )));
            };
            let reservation = budget.try_reserve(bgra.len())?;
            let mut rgba = bgra.to_vec();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            Ok(Ok(EmojiPixels {
                width,
                height,
                rgba,
                reservation,
            }))
        }
        BitmapData::Mask(_) => Ok(Err("the bitmap is a monochrome mask".to_owned())),
    }
}

/// `None` for an empty or unaddressable image.
fn rgba_len([width, height]: [u32; 2]) -> Option<usize> {
    let pixels = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    pixels.checked_mul(4).filter(|len| *len > 0)
}

/// Premultiplied sRGB RGBA8 in tight rows, charged to `reservation`.
#[derive(Debug)]
struct EmojiPixels {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    reservation: MemoryReservation,
}

impl EmojiPixels {
    /// Crops a wide bitmap to its square artwork: Noto centers 128x128 drawings on 136x128, while Figma's em cell holds the drawing alone.
    fn trim_side_padding(&mut self) {
        let (width, side) = (self.width as usize, self.height as usize);
        let Some(padding) = width.checked_sub(side).filter(|padding| *padding > 0) else {
            return;
        };
        let artwork = padding / 2..padding / 2 + side;
        let pixels = self.rgba.as_chunks::<4>().0.iter().enumerate();
        let has_wide_ink = pixels
            .filter(|(idx, _)| !artwork.contains(&(idx % width)))
            .any(|(_, px)| px[3] > 0);
        if has_wide_ink {
            return;
        }
        for y in 0..side {
            let row = (y * width + artwork.start) * 4;
            self.rgba.copy_within(row..row + side * 4, y * side * 4);
        }
        self.rgba.truncate(side * side * 4);
        self.width = self.height;
    }

    /// Keeps twice the target size for the bilinear sampler, which has no mips; an odd side ends the halving.
    fn reduced_for(mut self, target_px: f32) -> DesignResult<Self> {
        while self.width.max(self.height) as f32 / 2.0 >= 2.0 * target_px
            && self.width.is_multiple_of(2)
            && self.height.is_multiple_of(2)
        {
            self.halve();
        }
        self.rgba.shrink_to_fit();
        self.reservation.resize(self.rgba.capacity())?;
        Ok(self)
    }

    /// Averages 2x2 boxes in place: each output pixel sits at or before every box still to be read.
    fn halve(&mut self) {
        let stride = self.width as usize * 4;
        let (width, height) = (self.width / 2, self.height / 2);
        let mut out = 0;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let first = 2 * y * stride + 8 * x;
                for channel in first..first + 4 {
                    let sum = [0, 4, stride, stride + 4]
                        .into_iter()
                        .map(|offset| u16::from(self.rgba[channel + offset]))
                        .sum::<u16>();
                    self.rgba[out] = ((sum + 2) / 4) as u8;
                    out += 1;
                }
            }
        }
        self.rgba.truncate(out);
        (self.width, self.height) = (width, height);
    }

    fn into_raster(mut self) -> DesignResult<EmojiRaster> {
        // Sharing the pixels copies them, so both buffers exist for a moment.
        let len = self.rgba.len();
        self.reservation.resize(self.rgba.capacity() + len)?;
        let image = InlineImage::new(self.width, self.height, self.rgba)?;
        self.reservation.resize(len)?;
        Ok(EmojiRaster::Image {
            image,
            _reservation: self.reservation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::INTER_FONT_TTF;
    use crate::ir::RgbaImage;
    use crate::limits::ReservationHandle;
    use crate::raster::encode_rgba_png_deterministic;

    const PLAY: [u32; 2] = [0x25B6, 0xFE0F];

    fn unavailable_reason(fonts: &mut EmojiFonts, code_points: &[u32]) -> String {
        let budget = RequestMemoryBudget::default();
        let raster = fonts.rasterize(code_points, 18.0, &budget).unwrap();
        assert_eq!(budget.current_bytes(), 0);
        match raster {
            EmojiRaster::Unavailable(reason) => reason,
            EmojiRaster::Image { image, .. } => panic!("unexpected image {image:?}"),
        }
    }

    fn pixels(width: u32, height: u32, rgba: Vec<u8>) -> EmojiPixels {
        let reservation = RequestMemoryBudget::default()
            .try_reserve(rgba.capacity())
            .unwrap();
        EmojiPixels {
            width,
            height,
            rgba,
            reservation,
        }
    }

    fn straight_png(width: u32, height: u32, pixels: Vec<u8>) -> Vec<u8> {
        encode_rgba_png_deterministic(&RgbaImage {
            width,
            height,
            pixels,
            budget_guard: ReservationHandle::default(),
        })
        .unwrap()
    }

    #[test]
    fn without_a_color_font_the_emoji_is_unavailable() {
        let mut fonts = EmojiFonts::from_database(&Database::new());
        let reason = unavailable_reason(&mut fonts, &PLAY);
        assert_eq!(reason, "no color emoji font is installed");

        let mut db = Database::new();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        assert_eq!(db.len(), 1);
        let mut fonts = EmojiFonts::from_database(&db);
        assert!(fonts.faces.is_empty(), "Inter has no color tables");
        unavailable_reason(&mut fonts, &PLAY);
    }

    #[test]
    fn surrogate_code_points_are_unavailable() {
        let mut fonts = EmojiFonts::from_database(&Database::new());
        let reason = unavailable_reason(&mut fonts, &[0xD83D]);
        assert!(reason.contains("invalid Unicode scalar"), "{reason}");
    }

    #[test]
    fn png_bitmaps_are_premultiplied_and_bgra_ones_reordered() {
        let budget = RequestMemoryBudget::default();
        let png = straight_png(2, 1, vec![200, 100, 50, 128, 90, 80, 70, 0]);
        let decoded = decode_bitmap(&BitmapData::Png(&png), [2, 1], &budget)
            .unwrap()
            .unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, [100, 50, 25, 128, 0, 0, 0, 0]);

        let bgra = BitmapData::Bgra(&[10, 20, 30, 40]);
        let decoded = decode_bitmap(&bgra, [1, 1], &budget).unwrap().unwrap();
        assert_eq!(decoded.rgba, [30, 20, 10, 40]);
        assert!(decode_bitmap(&bgra, [2, 1], &budget).unwrap().is_err());
        assert!(decode_bitmap(&bgra, [0, 1], &budget).unwrap().is_err());
    }

    #[test]
    fn broken_png_is_unavailable_but_a_spent_budget_is_an_error() {
        let png = straight_png(2, 2, vec![255; 16]);
        let cut = BitmapData::Png(&png[..png.len() / 2]);
        let roomy = RequestMemoryBudget::default();
        assert!(decode_bitmap(&cut, [2, 2], &roomy).unwrap().is_err());

        let spent = RequestMemoryBudget::new(8);
        let err = decode_bitmap(&BitmapData::Png(&png), [2, 2], &spent).unwrap_err();
        assert!(matches!(err, DesignError::LimitExceeded { .. }), "{err}");
    }

    #[test]
    fn halving_averages_boxes_until_twice_the_target() {
        let row = [
            [0, 0, 0, 0],
            [8, 4, 0, 8],
            [40, 40, 40, 40],
            [40, 40, 40, 40],
        ]
        .concat();
        let halved = pixels(4, 2, row.repeat(2)).reduced_for(1.0).unwrap();
        assert_eq!((halved.width, halved.height), (2, 1));
        assert_eq!(halved.rgba, [4, 2, 0, 4, 40, 40, 40, 40]);
        assert_eq!(halved.reservation.bytes(), halved.rgba.capacity());

        let size = |width: u32, height: u32, target_px: f32| {
            let rgba = vec![255; (width * height * 4) as usize];
            let reduced = pixels(width, height, rgba).reduced_for(target_px).unwrap();
            assert!(reduced.rgba.iter().all(|v| *v == 255));
            (reduced.width, reduced.height)
        };
        assert_eq!(size(136, 128, 18.0), (68, 64));
        assert_eq!(size(136, 128, 40.0), (136, 128));
        assert_eq!(size(136, 128, 1.0), (17, 16));
    }

    #[test]
    fn side_padding_is_trimmed_to_the_square_artwork_only_when_transparent() {
        let trimmed = |width: u32, height: u32, rgba: Vec<u8>| {
            let mut pixels = pixels(width, height, rgba);
            pixels.trim_side_padding();
            assert_eq!(
                rgba_len([pixels.width, pixels.height]),
                Some(pixels.rgba.len())
            );
            (pixels.width, pixels.height, pixels.rgba)
        };
        let (clear, ink) = ([0; 4], |v: u8| [v; 4]);

        let padded = [clear, ink(1), ink(2), clear, clear, ink(3), ink(4), clear].concat();
        let artwork = [ink(1), ink(2), ink(3), ink(4)].concat();
        assert_eq!(trimmed(4, 2, padded), (2, 2, artwork.clone()));
        let odd = [ink(1), ink(2), clear, ink(3), ink(4), clear].concat();
        assert_eq!(trimmed(3, 2, odd), (2, 2, artwork.clone()));

        // A drawing that is narrower than the square keeps the rest of its padding.
        let narrow = [clear, clear, ink(1), clear, clear, clear, ink(2), clear].concat();
        let kept = [clear, ink(1), clear, ink(2)].concat();
        assert_eq!(trimmed(4, 2, narrow), (2, 2, kept));

        for column in [0, 3] {
            let mut wide = vec![0; 4 * 2 * 4];
            wide[4 * (4 + column) + 3] = 1;
            assert_eq!(trimmed(4, 2, wide.clone()), (4, 2, wide));
        }
        assert_eq!(trimmed(2, 2, artwork.clone()), (2, 2, artwork));
        assert_eq!(trimmed(1, 2, vec![0; 8]), (1, 2, vec![0; 8]));
    }

    #[test]
    fn raster_reservation_covers_exactly_the_shared_pixels() {
        let raster = pixels(2, 2, vec![7; 16]).into_raster().unwrap();
        let EmojiRaster::Image {
            image,
            _reservation: reservation,
        } = raster
        else {
            panic!("expected an image");
        };
        assert_eq!((image.width(), image.height()), (2, 2));
        assert_eq!(reservation.bytes(), image.rgba().len());
    }
}

#[cfg(test)]
#[path = "emoji_tests.rs"]
mod emoji_tests;
