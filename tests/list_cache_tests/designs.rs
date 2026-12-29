//! The designs whose cached pictures are compared with uncached ones.

use std::path::Path;

use akort_design::kiwi::{
    KiwiValue, ZipWriteEntry, decode_binary_schema, decode_fig_container, decode_message,
    encode_fig_container, encode_message, read_zip_archive, write_zip_archive,
};
use image::ImageFormat;
use tempfile::TempDir;

use crate::common::{add_asset, picture, write_file};

pub const FEATURES: &str = "features.akdesign";

pub struct Images {
    pub png: String,
    pub jpg: String,
    pub webp: String,
    pub tile: String,
}

pub fn add_images(root: &Path) -> Images {
    Images {
        png: add_asset(root, &picture(48, 32, 1, ImageFormat::Png), "png"),
        jpg: add_asset(root, &picture(40, 40, 2, ImageFormat::Jpeg), "jpg"),
        webp: add_asset(root, &picture(24, 24, 3, ImageFormat::WebP), "webp"),
        tile: add_asset(root, &picture(12, 12, 4, ImageFormat::Png), "png"),
    }
}

// Noise and texture are recorded as skipped, because the engine has their drawing switched off.
/// One single-file design with an artboard for each feature, over a page with something below the lenses.
pub fn features_source(img: &Images) -> String {
    let Images {
        png,
        jpg,
        webp,
        tile,
    } = img;
    format!(
        r##"design "features" version=1 {{
  tokens "Theme" modes=[light, dark] {{
    color surface = #f1f5f9 dark=#0f172a
    color accent = #2563eb dark=#f59e0b
  }}

  page "Home" id="p.home" {{
    artboard "Text" id="text" x=0 y=0 w=240 h=160 fill=$surface {{
      text "Plain under strike" id="text.plain" x=8 y=8 w=220 h=20 size=14 fill=#111827 decoration=underline
      text "Struck" id="text.strike" x=8 y=30 w=220 h=20 size=14 fill=$accent decoration=strikethrough
      text "Head " id="text.spans" x=8 y=54 w=220 h=40 size=16 fill=#111827 {{
        span "bold" weight=700
        span " lined" decoration=underline italic=true
      }}
      text "Ship 🚀✨ 👨‍👩‍👧" id="text.emoji" x=8 y=100 w=220 h=40 size=20 fill=#111827
    }}

    artboard "Images" id="images" x=260 y=0 w=240 h=160 fill=#ffffff {{
      rect "Png" id="img.png" x=8 y=8 w=64 h=48 {{ fill image "{png}" }}
      rect "Jpg" id="img.jpg" x=80 y=8 w=64 h=48 {{ fill image "{jpg}" scale=fit }}
      rect "Webp" id="img.webp" x=152 y=8 w=64 h=48 {{ fill image "{webp}" scale=tile scaling-factor=0.5 }}
      rect "Filtered" id="img.filtered" x=8 y=64 w=64 h=48 {{ fill image "{png}" filters=[0.3, 0.2, -0.4, 0.1, 0, 0.2, -0.1] }}
      rect "Turned" id="img.turned" x=80 y=64 w=64 h=48 {{ fill image "{jpg}" scale=fill rotation=90 }}
      rect "Cropped" id="img.crop" x=152 y=64 w=64 h=48 {{ fill image "{png}" scale=crop transform=[0.5, 0, 0.25, 0, 0.5, 0.25] }}
    }}

    artboard "Effects" id="fx" x=520 y=0 w=240 h=160 fill=#e2e8f0 {{
      rect "Drop" id="fx.drop" x=12 y=12 w=60 h=40 fill=#ffffff radius=8 {{
        shadow x=2 y=4 blur=8 spread=2 color=#00000080
      }}
      rect "Cut" id="fx.cut" x=90 y=12 w=60 h=40 fill=#ffffff40 {{
        shadow x=6 y=6 blur=4 spread=0 color=#ff000080 behind=false
      }}
      rect "Inner" id="fx.inner" x=168 y=12 w=60 h=40 fill=#ffffff radius=8 {{
        inner-shadow x=0 y=3 blur=6 spread=1 color=#000000a0
      }}
      rect "Blur" id="fx.blur" x=12 y=70 w=60 h=40 fill=#ef4444 {{ blur 6 }}
      rect "Progressive" id="fx.progressive" x=90 y=70 w=60 h=60 fill=#10b981 {{
        blur 12 start-radius=0 start=[0.5, 0] end=[0.5, 1]
      }}
      rect "Outside" id="fx.outside" x=168 y=70 w=60 h=40 fill=#ffffff40 radius=10 {{
        stroke #111827 weight=6 align=outside
      }}
      rect "Inside" id="fx.inside" x=168 y=116 w=60 h=36 fill=#fbbf24 radius=10 {{
        stroke #111827 weight=4 align=inside
      }}
    }}

    artboard "Grain" id="grain" x=780 y=0 w=240 h=160 fill=#64748b {{
      rect "Mono" id="grain.mono" x=8 y=8 w=60 h=60 fill=#ffffff {{ noise mono size=[2, 2] density=0.5 color=#000000c0 }}
      rect "Duo" id="grain.duo" x=80 y=8 w=60 h=60 fill=#ffffff {{ noise duo size=[3, 3] density=0.6 secondary-color=#00ff00ff }}
      rect "Multi" id="grain.multi" x=152 y=8 w=60 h=60 fill=#ffffff {{ noise multi size=[2, 2] density=0.7 opacity=0.8 }}
      rect "Texture" id="grain.texture" x=8 y=80 w=60 h=60 fill=#3b82f6 radius=12 {{ texture size=[2, 2] radius=4 }}
      rect "Glass" id="grain.glass" x=60 y=90 w=120 h=50 fill=#ffffff20 radius=16 {{
        glass depth=12 refraction=0.8 light=0.6 angle=45 dispersion=0.5 frost=4
      }}
    }}

    artboard "Clips" id="clips" x=0 y=180 w=240 h=160 fill=#ffffff {{
      frame "Clip" id="clip.frame" x=8 y=8 w=70 h=60 radius=16 clip=true fill=#cbd5e1 {{
        ellipse "Over" id="clip.over" x=30 y=20 w=70 h=60 fill=#ef4444
      }}
      group "Alpha" id="mask.alpha" x=90 y=8 w=60 h=60 {{
        ellipse "M" id="mask.alpha.m" x=0 y=0 w=50 h=50 fill=#000000 mask=alpha
        rect "C" id="mask.alpha.c" x=10 y=10 w=50 h=50 fill=#2563eb
      }}
      group "Vector" id="mask.vector" x=160 y=8 w=60 h=60 {{
        ellipse "M" id="mask.vector.m" x=0 y=0 w=50 h=50 fill=#00000040 mask=vector
        rect "C" id="mask.vector.c" x=10 y=10 w=50 h=50 fill=#16a34a
      }}
      group "Luma" id="mask.luma" x=8 y=90 w=60 h=60 {{
        rect "M" id="mask.luma.m" x=0 y=0 w=50 h=50 mask=luminance {{ fill linear(#000000 0, #ffffff 1) }}
        rect "C" id="mask.luma.c" x=10 y=10 w=50 h=50 fill=#9333ea
      }}
      boolean "Union" id="bool.union" x=90 y=90 w=50 h=50 op=union fill=#f97316 {{
        rect "a" id="bool.union.a" x=0 y=0 w=30 h=30
        ellipse "b" id="bool.union.b" x=15 y=15 w=30 h=30
      }}
      boolean "Subtract" id="bool.sub" x=140 y=90 w=50 h=50 op=subtract fill=#0ea5e9 {{
        rect "a" id="bool.sub.a" x=0 y=0 w=40 h=40
        ellipse "b" id="bool.sub.b" x=15 y=15 w=30 h=30
      }}
      boolean "Intersect" id="bool.and" x=190 y=90 w=50 h=50 op=intersect fill=#e11d48 {{
        rect "a" id="bool.and.a" x=0 y=0 w=30 h=30
        ellipse "b" id="bool.and.b" x=10 y=10 w=30 h=30
      }}
      boolean "Exclude" id="bool.xor" x=190 y=40 w=50 h=50 op=exclude fill=#14b8a6 {{
        rect "a" id="bool.xor.a" x=0 y=0 w=30 h=30
        ellipse "b" id="bool.xor.b" x=10 y=10 w=30 h=30
      }}
    }}

    rect "Tile" id="tile" x=260 y=180 w=24 h=24 {{ fill image "{tile}" }}
    frame "Nest" id="nest" x=300 y=180 w=48 h=48 fill=#fde68a {{
      rect "Inner" id="nest.inner" x=4 y=4 w=40 h=40 {{ fill pattern "tile" spacing=[0.25, 0.25] }}
    }}
    artboard "Patterns" id="patterns" x=360 y=180 w=240 h=160 fill=#ffffff {{
      rect "Grid" id="pat.grid" x=8 y=8 w=100 h=70 {{ fill pattern "tile" tile=grid spacing=[0.1, 0.1] }}
      rect "Hex" id="pat.hex" x=120 y=8 w=100 h=70 {{ fill pattern "tile" tile=horizontal-hexagonal scale=0.75 }}
      rect "Nested" id="pat.nested" x=8 y=84 w=212 h=70 radius=12 {{ fill pattern "nest" }}
    }}

    rect "Below" id="below" x=620 y=190 w=90 h=90 {{ fill image "{png}" }}
    rect "BelowPattern" id="below.pattern" x=690 y=230 w=90 h=90 {{ fill pattern "nest" }}
    rect "Lens" id="lens" x=640 y=210 w=110 h=80 fill=#ffffff30 radius=12 {{ backdrop-blur 6 }}
    rect "GlassLens" id="glasslens" x=650 y=250 w=100 h=60 fill=#ffffff20 radius=20 {{
      glass depth=14 refraction=0.7 light=0.5 frost=2
    }}

    component "Chip" id="chip" x=800 y=200 w=100 h=40 fill=$accent radius=8 {{
      text "Label" id="chip.label" x=8 y=8 w=80 h=20 size=14 fill=#ffffff
      slot "tail"
    }}
    artboard "Uses" id="uses" x=800 y=260 w=240 h=120 fill=#ffffff {{
      instance "One" id="uses.one" component="chip" x=8 y=8 w=100 h=40 {{
        override "chip.label" text="Changed"
        slot "tail" {{
          rect "Dot" id="uses.one.dot" x=80 y=12 w=12 h=12 fill=#000000
        }}
      }}
      instance "Two" id="uses.two" component="chip" x=120 y=8 w=100 h=40
    }}
  }}
}}
"##
    )
}

pub fn features_workspace() -> (TempDir, Images) {
    let dir = TempDir::new().expect("tempdir");
    let images = add_images(dir.path());
    write_file(dir.path(), FEATURES, features_source(&images).as_bytes());
    (dir, images)
}

/// A split project with a theme file; `extra_manifest` is appended to `akdesign.toml`.
pub fn split_workspace(extra_manifest: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let img = add_images(dir.path());
    let manifest = format!(
        r##"name = "split"
color_profile = "Srgb"
pages = ["pages/home.akdesign"]

[rules]
strict_ids = false
forbid_placeholder_names = false
allow_orphan_assets = true
require_tokens = false

[page_root_order]
"pages/home.akdesign" = ["hero", "chip"]
{extra_manifest}"##
    );
    let tokens = r##"design "split" version=1 {
  tokens "Palette" modes=[light, dark] {
    color surface = #f1f5f9 dark=#0f172a
    color accent = #2563eb dark=#60a5fa
  }
}
"##;
    let theme = r##"design "split" version=1 {
  tokens "Palette" modes=[light, dark] {
    color surface = #fee2e2 dark=#450a0a
    color accent = #dc2626 dark=#fca5a5
  }
}
"##;
    let chip = r##"design "split" version=1 {
  component "Chip" id="chip" x=300 y=0 w=120 h=40 fill=#e5e7eb {
    text "Label" id="chip.label" x=8 y=8 w=80 h=20 size=14 fill=#111827
    slot "tail"
  }
}
"##;
    let hero = format!(
        r##"use "tokens/theme.akdesign" as theme
use "components/chip.akdesign" as chip

design "split" version=1 {{
  artboard "Hero" id="hero" x=0 y=0 w=240 h=160 fill=$theme.surface clip=true {{
    frame "Card" id="hero.card" x=16 y=16 w=208 h=128 fill=#ffffff radius=12 clip=true {{
      rect "Banner" id="hero.banner" x=12 y=12 w=48 h=32 {{ fill image "{}" }}
      rect "Badge" id="hero.badge" x=72 y=12 w=120 h=32 fill=$theme.accent radius=8
      instance "One" id="hero.chip" component="chip.chip" x=12 y=60 w=120 h=40 {{
        override "chip.label" text="Changed"
        slot "tail" {{
          rect "Dot" id="hero.chip.dot" x=100 y=12 w=12 h=12 fill=#000000
        }}
      }}
    }}
  }}
}}
"##,
        img.png
    );
    let page = r##"use "components/chip.akdesign" as chip
use "screens/hero.akdesign" as hero

design "split" version=1 {
  page "Home" id="p.home" {
  }
}
"##;
    for (rel, text) in [
        ("akdesign.toml", manifest.as_str()),
        ("tokens/theme.akdesign", tokens),
        ("themes/red.akdesign", theme),
        ("components/chip.akdesign", chip),
        ("screens/hero.akdesign", &hero),
        ("pages/home.akdesign", page),
    ] {
        write_file(dir.path(), rel, text.as_bytes());
    }
    dir
}

/// A `.fig` whose one text holds a saved emoji glyph, as a file of Figma does; only such a list asks for an emoji font.
pub fn emoji_fig() -> Vec<u8> {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "e.akdesign",
        b"design \"e\" version=1 {\n  artboard \"A\" id=\"a\" w=80 h=40 fill=#ffffff {\n    text \"Play\" id=\"play\" x=4 y=4 w=60 h=28 size=18 fill=#000000\n  }\n}\n",
    );
    let artifact = crate::common::engine(dir.path())
        .compile_to_fig("e.akdesign", None, None)
        .expect("compile");
    let fig = std::fs::read(dir.path().join(artifact.path)).expect("read compiled");
    with_emoji_code_points(&fig)
}

/// The writer does not say the code points of a glyph, so they are put into the message.
fn with_emoji_code_points(fig: &[u8]) -> Vec<u8> {
    let mut entries = read_zip_archive(fig).expect("zip");
    let container = decode_fig_container(&entries["canvas.fig"]).expect("container");
    let schema = decode_binary_schema(&container.schema_raw).expect("schema");
    let mut message = decode_message(&schema, "Message", &container.data_raw).expect("message");
    assert_eq!(mark_first_glyphs(&mut message), 1, "one text with glyphs");
    let data = encode_message(&schema, "Message", &message).expect("encode");
    let canvas = encode_fig_container(
        container.kind,
        container.version,
        &container.schema_raw,
        &data,
    )
    .expect("encode container");
    entries.insert("canvas.fig".to_owned(), canvas);
    let entries = entries
        .into_iter()
        .map(|(name, data)| {
            (
                name,
                ZipWriteEntry {
                    data,
                    deflate: false,
                },
            )
        })
        .collect();
    write_zip_archive(&entries).expect("zip")
}

fn mark_first_glyphs(value: &mut KiwiValue) -> usize {
    match value {
        KiwiValue::Array(items) => items.iter_mut().map(mark_first_glyphs).sum(),
        KiwiValue::Object(fields) => {
            let mut found = 0;
            if let Some(KiwiValue::Object(derived)) = fields.get_mut("derivedTextData")
                && let Some(KiwiValue::Array(glyphs)) = derived.get_mut("glyphs")
                && let Some(KiwiValue::Object(glyph)) = glyphs.first_mut()
            {
                let points = vec![KiwiValue::Uint(0x25B6), KiwiValue::Uint(0xFE0F)];
                glyph.insert("emojiCodePoints".to_owned(), KiwiValue::Array(points));
                found = 1;
            }
            found + fields.values_mut().map(mark_first_glyphs).sum::<usize>()
        }
        _ => 0,
    }
}
