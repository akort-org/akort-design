//! Color emoji rendering.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use cosmic_text::fontdb::{Database, FaceInfo, ID, Weight};
use cosmic_text::harfrust::{BufferFlags, UnicodeBuffer};
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    bitmap::{BitmapData, BitmapGlyph},
    color::ColorGlyphFormat,
    instance::Size,
    raw::TableProvider,
};
use cosmic_text::{CacheKey, CacheKeyFlags, Font, FontSystem, SwashCache, SwashContent};

use crate::assets::png_budget::decode_png_stream;
use crate::error::{DesignError, DesignResult};
use crate::ir::{AssetStream, EmojiSource};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::InlineImage;

pub(crate) const FIGMA_EMOJI_FAMILY: &str = "Apple Color Emoji";
const NOTO_EMOJI_FAMILY: &str = "Noto Color Emoji";
/// Figma's own preference: its default emoji set is Apple's, then Noto.
const PREFERRED_FAMILIES: [&str; 2] = [FIGMA_EMOJI_FAMILY, NOTO_EMOJI_FAMILY];
const VARIATION_SELECTOR_16: char = '\u{FE0F}';
const MAX_CACHED_EMOJI_SETS: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FONT_FILE_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_DIR_DEPTH: usize = 16;

pub(crate) fn is_figma_emoji_family(family: &str) -> bool {
    family.eq_ignore_ascii_case(FIGMA_EMOJI_FAMILY)
}

#[derive(Debug)]
pub(crate) enum EmojiRaster {
    /// The reservation covers the pixels of `image`.
    Image {
        image: InlineImage,
        family: String,
        _reservation: MemoryReservation,
    },
    /// Why the chosen emoji source cannot draw the sequence.
    Unavailable(String),
}

#[cfg(not(target_arch = "wasm32"))]
type FileStamp = (u64, Option<std::time::SystemTime>);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EmojiCacheKey {
    source: EmojiSource,
    font_dirs: Vec<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    dir_stamps: Vec<Vec<(PathBuf, FileStamp)>>,
    #[cfg(not(target_arch = "wasm32"))]
    file_stamp: Option<FileStamp>,
}

impl EmojiCacheKey {
    fn for_request(source: &EmojiSource, extra_font_dirs: &[PathBuf]) -> Self {
        match source {
            EmojiSource::FontFile(_path) => Self {
                source: source.clone(),
                font_dirs: Vec::new(),
                #[cfg(not(target_arch = "wasm32"))]
                dir_stamps: Vec::new(),
                #[cfg(not(target_arch = "wasm32"))]
                file_stamp: std::fs::metadata(_path)
                    .ok()
                    .filter(|meta| meta.is_file())
                    .map(|meta| (meta.len(), meta.modified().ok())),
            },
            EmojiSource::Auto | EmojiSource::Apple | EmojiSource::Noto => {
                let font_dirs = effective_font_dirs(extra_font_dirs);
                #[cfg(not(target_arch = "wasm32"))]
                let dir_stamps = font_dirs.iter().map(|dir| stamp_font_dir(dir)).collect();
                Self {
                    source: source.clone(),
                    font_dirs,
                    #[cfg(not(target_arch = "wasm32"))]
                    dir_stamps,
                    #[cfg(not(target_arch = "wasm32"))]
                    file_stamp: None,
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn stamp_font_dir(dir: &std::path::Path) -> Vec<(PathBuf, FileStamp)> {
    fn walk(dir: &std::path::Path, depth: usize, out: &mut Vec<(PathBuf, FileStamp)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if depth > 0 {
                    walk(&path, depth - 1, out);
                }
            } else if meta.is_file() && is_font_extension(&path) {
                out.push((path, (meta.len(), meta.modified().ok())));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, MAX_DIR_DEPTH, &mut out);
    out.sort();
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn is_font_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| {
            ["ttf", "otf", "ttc", "otc"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

fn emoji_cache() -> &'static Mutex<BTreeMap<EmojiCacheKey, Arc<Mutex<EmojiFonts>>>> {
    static FONTS: OnceLock<Mutex<BTreeMap<EmojiCacheKey, Arc<Mutex<EmojiFonts>>>>> =
        OnceLock::new();
    FONTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Draws one emoji sequence for a box `target_px` pixels wide; running out of budget is an error.
pub(crate) fn rasterize_emoji(
    code_points: &[u32],
    target_px: f32,
    source: &EmojiSource,
    extra_font_dirs: &[PathBuf],
    budget: &RequestMemoryBudget,
) -> DesignResult<EmojiRaster> {
    let key = EmojiCacheKey::for_request(source, extra_font_dirs);
    let entry = {
        let mut cache = emoji_cache()
            .lock()
            .map_err(|_| DesignError::Internal("emoji font cache mutex poisoned".to_owned()))?;
        if let Some(existing) = cache.get(&key) {
            Arc::clone(existing)
        } else {
            let loaded = EmojiFonts::load(&key);
            if loaded.faces.is_empty() {
                let mut loaded = loaded;
                drop(cache);
                return loaded.rasterize(code_points, target_px, budget);
            }
            if cache.len() >= MAX_CACHED_EMOJI_SETS {
                cache.clear();
            }
            let loaded = Arc::new(Mutex::new(loaded));
            cache.insert(key, Arc::clone(&loaded));
            loaded
        }
    };
    entry
        .lock()
        .map_err(|_| DesignError::Internal("emoji font mutex poisoned".to_owned()))?
        .rasterize(code_points, target_px, budget)
}

#[cfg(not(target_arch = "wasm32"))]
fn effective_font_dirs(extra_font_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = extra_font_dirs.to_vec();
    if let Some(env_dirs) = std::env::var_os("OPENPENCIL_FONT_DIRS") {
        dirs.extend(std::env::split_paths(&env_dirs).filter(|dir| !dir.as_os_str().is_empty()));
    }
    dirs
}

#[cfg(target_arch = "wasm32")]
fn effective_font_dirs(_extra_font_dirs: &[PathBuf]) -> Vec<PathBuf> {
    Vec::new()
}

/// Color faces in order of preference for one [`EmojiSource`].
struct EmojiFonts {
    source: EmojiSource,
    faces: Vec<EmojiFace>,
    load_error: Option<String>,
    swash: SwashCache,
}

impl EmojiFonts {
    fn load(key: &EmojiCacheKey) -> Self {
        match &key.source {
            EmojiSource::FontFile(path) => Self::from_font_file(path),
            EmojiSource::Auto | EmojiSource::Apple | EmojiSource::Noto => {
                Self::from_installed_dirs(&key.source, &key.font_dirs)
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn from_font_file(path: &std::path::Path) -> Self {
        let source = EmojiSource::FontFile(path.to_path_buf());
        let fail = |msg: String| Self {
            source: source.clone(),
            faces: Vec::new(),
            load_error: Some(msg),
            swash: SwashCache::new(),
        };
        let shown = path.display();
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                return fail(format!(
                    "requested emoji font `{shown}` cannot be read: {err}"
                ));
            }
        };
        if meta.len() > MAX_FONT_FILE_BYTES {
            let limit = MAX_FONT_FILE_BYTES / (1024 * 1024);
            return fail(format!(
                "requested emoji font `{shown}` is larger than {limit} MiB"
            ));
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                return fail(format!(
                    "requested emoji font `{shown}` cannot be read: {err}"
                ));
            }
        };
        let mut db = Database::new();
        let ids = db.load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(bytes)));
        if ids.is_empty() {
            return fail(format!(
                "requested emoji font `{shown}` is not a usable font"
            ));
        }
        let mut faces: Vec<&FaceInfo> = db
            .faces()
            .filter(|face| {
                db.with_face_data(face.id, has_color_glyphs)
                    .unwrap_or(false)
            })
            .collect();
        if faces.is_empty() {
            return fail(format!(
                "requested emoji font `{shown}` has no color emoji glyphs"
            ));
        }
        faces.sort_by_key(|a| a.index);
        Self {
            source,
            faces: faces.into_iter().map(EmojiFace::new).collect(),
            load_error: None,
            swash: SwashCache::new(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn from_font_file(path: &std::path::Path) -> Self {
        Self {
            source: EmojiSource::FontFile(path.to_path_buf()),
            faces: Vec::new(),
            load_error: Some(format!(
                "requested emoji font `{}` cannot be loaded on wasm32",
                path.display()
            )),
            swash: SwashCache::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn from_installed_dirs(source: &EmojiSource, font_dirs: &[PathBuf]) -> Self {
        let mut ranked: Vec<(usize, FaceInfo)> = Vec::new();
        for (rank, dir) in font_dirs.iter().enumerate() {
            let mut db = Database::new();
            db.load_fonts_dir(dir);
            collect_color_faces(&db, source, rank, &mut ranked);
        }
        let mut sys = Database::new();
        sys.load_system_fonts();
        collect_color_faces(&sys, source, font_dirs.len(), &mut ranked);
        ranked.sort_by(|(ra, a), (rb, b)| compare_ranked_faces((*ra, a), (*rb, b)));
        Self {
            source: source.clone(),
            faces: ranked
                .into_iter()
                .map(|(_, info)| EmojiFace::new(&info))
                .collect(),
            load_error: None,
            swash: SwashCache::new(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn from_installed_dirs(source: &EmojiSource, _font_dirs: &[PathBuf]) -> Self {
        Self::from_database_for_source(&Database::new(), source.clone())
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    fn from_database_for_source(db: &Database, source: EmojiSource) -> Self {
        let mut ranked: Vec<(usize, FaceInfo)> = Vec::new();
        collect_color_faces(db, &source, 0, &mut ranked);
        ranked.sort_by(|(ra, a), (rb, b)| compare_ranked_faces((*ra, a), (*rb, b)));
        Self {
            source,
            faces: ranked
                .into_iter()
                .map(|(_, info)| EmojiFace::new(&info))
                .collect(),
            load_error: None,
            swash: SwashCache::new(),
        }
    }

    fn rasterize(
        &mut self,
        code_points: &[u32],
        target_px: f32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<EmojiRaster> {
        let unavailable = |reason: String| Ok(EmojiRaster::Unavailable(reason));
        let text: Option<String> = code_points.iter().copied().map(char::from_u32).collect();
        let Some(text) = text else {
            return unavailable("the sequence holds an invalid Unicode scalar value".to_owned());
        };
        if let Some(err) = &self.load_error {
            return unavailable(err.clone());
        }
        if self.faces.is_empty() {
            return unavailable(missing_source_reason(&self.source));
        }
        let mut reasons = Vec::with_capacity(self.faces.len());
        for face in &mut self.faces {
            match face.rasterize(&mut self.swash, &text, target_px, budget)? {
                Ok(mut pixels) => {
                    pixels.trim_side_padding();
                    return pixels
                        .reduced_for(target_px)?
                        .into_raster(face.family.clone());
                }
                Err(reason) => reasons.push(format!("{}: {reason}", face.family)),
            }
        }
        let detail = reasons.join("; ");
        unavailable(format!(
            "requested emoji source `{}` could not draw it ({detail})",
            self.source
        ))
    }
}

fn missing_source_reason(source: &EmojiSource) -> String {
    match source {
        EmojiSource::Auto => {
            "no color emoji font is installed (requested emoji source `auto`)".to_owned()
        }
        EmojiSource::Apple => {
            format!("requested emoji source `apple` (`{FIGMA_EMOJI_FAMILY}`) is not installed")
        }
        EmojiSource::Noto => {
            format!("requested emoji source `noto` (`{NOTO_EMOJI_FAMILY}`) is not installed")
        }
        EmojiSource::FontFile(path) => format!(
            "requested emoji font `{}` has no color emoji glyphs",
            path.display()
        ),
    }
}

fn face_matches_source(face: &FaceInfo, source: &EmojiSource) -> bool {
    let has_family = |wanted: &str| {
        face.families
            .iter()
            .any(|(family, _)| family.eq_ignore_ascii_case(wanted))
    };
    match source {
        EmojiSource::Auto | EmojiSource::FontFile(_) => true,
        EmojiSource::Apple => has_family(FIGMA_EMOJI_FAMILY),
        EmojiSource::Noto => has_family(NOTO_EMOJI_FAMILY),
    }
}

fn collect_color_faces(
    db: &Database,
    source: &EmojiSource,
    source_rank: usize,
    out: &mut Vec<(usize, FaceInfo)>,
) {
    for face in db.faces() {
        if !face_matches_source(face, source) {
            continue;
        }
        if db
            .with_face_data(face.id, has_color_glyphs)
            .unwrap_or(false)
        {
            out.push((source_rank, face.clone()));
        }
    }
}

pub(crate) fn has_color_glyphs(data: &[u8], index: u32) -> bool {
    FontRef::from_index(data, index).is_ok_and(|font| {
        let has = |tag| font.table_data(Tag::new(tag)).is_some();
        has(b"sbix") || (has(b"CBDT") && has(b"CBLC")) || (has(b"COLR") && has(b"CPAL"))
    })
}

fn family_name(face: &FaceInfo) -> &str {
    let family = face.families.first().map(|(name, _)| name.as_str());
    family.unwrap_or(&face.post_script_name)
}

fn compare_ranked_faces(
    (rank_a, a): (usize, &FaceInfo),
    (rank_b, b): (usize, &FaceInfo),
) -> Ordering {
    let preferred = |face: &FaceInfo| {
        PREFERRED_FAMILIES
            .iter()
            .position(|name| {
                face.families
                    .iter()
                    .any(|(family, _)| family.eq_ignore_ascii_case(name))
            })
            .unwrap_or(PREFERRED_FAMILIES.len())
    };
    preferred(a)
        .cmp(&preferred(b))
        .then_with(|| rank_a.cmp(&rank_b))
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
    fn new(info: &FaceInfo) -> Self {
        let mut db = Database::new();
        let id = db.push_face_info(info.clone());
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

    fn into_raster(mut self, family: String) -> DesignResult<EmojiRaster> {
        // Sharing the pixels copies them, so both buffers exist for a moment.
        let len = self.rgba.len();
        self.reservation.resize(self.rgba.capacity() + len)?;
        let image = InlineImage::new(self.width, self.height, self.rgba)?;
        self.reservation.resize(len)?;
        Ok(EmojiRaster::Image {
            image,
            family,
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
        let mut fonts = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Auto);
        let reason = unavailable_reason(&mut fonts, &PLAY);
        assert!(
            reason.contains("no color emoji font is installed"),
            "{reason}"
        );
        assert!(reason.contains("auto"), "{reason}");

        let mut db = Database::new();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        assert_eq!(db.len(), 1);
        let mut fonts = EmojiFonts::from_database_for_source(&db, EmojiSource::Auto);
        assert!(fonts.faces.is_empty(), "Inter has no color tables");
        unavailable_reason(&mut fonts, &PLAY);
    }

    #[test]
    fn explicit_sources_name_what_was_requested_when_missing_or_unusable() {
        let mut apple = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Apple);
        let reason = unavailable_reason(&mut apple, &PLAY);
        assert!(
            reason.contains("apple") && reason.contains(FIGMA_EMOJI_FAMILY),
            "{reason}"
        );

        let mut noto = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Noto);
        let reason = unavailable_reason(&mut noto, &PLAY);
        assert!(
            reason.contains("noto") && reason.contains(NOTO_EMOJI_FAMILY),
            "{reason}"
        );

        let dir = tempfile::tempdir().expect("dir");
        let missing = dir.path().join("missing.ttf");
        let mut missing_fonts = EmojiFonts::from_font_file(&missing);
        let reason = unavailable_reason(&mut missing_fonts, &PLAY);
        assert!(reason.contains("missing.ttf"), "{reason}");

        let plain = dir.path().join("Inter.ttf");
        std::fs::write(&plain, INTER_FONT_TTF).expect("write inter");
        let mut plain_fonts = EmojiFonts::from_font_file(&plain);
        let reason = unavailable_reason(&mut plain_fonts, &PLAY);
        assert!(
            reason.contains("Inter.ttf") && reason.contains("no color"),
            "{reason}"
        );
    }

    #[test]
    fn surrogate_code_points_are_unavailable() {
        let mut fonts = EmojiFonts::from_database_for_source(&Database::new(), EmojiSource::Auto);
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
        let raster = pixels(2, 2, vec![7; 16])
            .into_raster(FIGMA_EMOJI_FAMILY.to_owned())
            .unwrap();
        let EmojiRaster::Image {
            image,
            family,
            _reservation: reservation,
        } = raster
        else {
            panic!("expected an image");
        };
        assert_eq!(family, FIGMA_EMOJI_FAMILY);
        assert!(is_figma_emoji_family(&family));
        assert!(!is_figma_emoji_family(NOTO_EMOJI_FAMILY));
        assert_eq!((image.width(), image.height()), (2, 2));
        assert_eq!(reservation.bytes(), image.rgba().len());
    }

    #[test]
    fn font_dir_changes_invalidate_emoji_cache_and_empty_results_are_not_pinned() {
        let dir = tempfile::tempdir().expect("dir");
        let dirs = [dir.path().to_path_buf()];
        let key_empty = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);

        let budget = RequestMemoryBudget::default();
        let res = rasterize_emoji(&PLAY, 18.0, &EmojiSource::Apple, &dirs, &budget).unwrap();
        assert!(matches!(res, EmojiRaster::Unavailable(_)));
        assert!(
            !emoji_cache().lock().unwrap().contains_key(&key_empty),
            "empty emoji font lookup must not be pinned in the process cache"
        );

        let font_path = dir.path().join("Added.ttf");
        std::fs::write(&font_path, INTER_FONT_TTF).expect("write font");
        let key_added = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);
        assert_ne!(
            key_empty, key_added,
            "adding a font file to a font dir must change the emoji cache key"
        );

        let grown = [INTER_FONT_TTF, &[0]].concat();
        std::fs::write(&font_path, grown).expect("grow font");
        let key_grown = EmojiCacheKey::for_request(&EmojiSource::Apple, &dirs);
        assert_ne!(
            key_added, key_grown,
            "modifying a font file in a font dir must change the emoji cache key"
        );
    }
}
