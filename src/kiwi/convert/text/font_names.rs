//! The name of a font style, which Figma looks up letter by letter: a font whose name it does not know is missing.
use std::collections::BTreeMap;

use cosmic_text::skrifa::{FontRef, MetadataProvider, Tag, string::StringId};

use crate::ir::{FontFaceData, FontSpec};

use super::infer_font_weight_and_italic;

/// What stands between the words of names like "Semi Bold", in the fonts that Figma itself offers.
///
/// Read from the texts of six real files. This goes before the font file: the Inter that comes with this program says
/// "SemiBold", but the one of Figma "Semi Bold".
const SPELLINGS: [(&str, &str); 6] = [
    ("Inter", " "),
    ("DM Sans", ""),
    ("IBM Plex Sans", ""),
    ("IBM Plex Serif", ""),
    ("Nunito Sans", ""),
    ("Roboto", ""),
];

/// The name of a style that only gives its weight and slant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StyleName {
    pub(crate) name: String,
    /// Nobody could be asked how the font spells it.
    pub(crate) is_guess: bool,
}

/// The parts of the name of a weight.
fn words(weight: u16) -> (&'static str, &'static str) {
    match weight {
        ..=150 => ("Thin", ""),
        151..=250 => ("Extra", "Light"),
        251..=350 => ("Light", ""),
        351..=450 => ("Regular", ""),
        451..=550 => ("Medium", ""),
        551..=650 => ("Semi", "Bold"),
        651..=750 => ("Bold", ""),
        751..=850 => ("Extra", "Bold"),
        851.. => ("Black", ""),
    }
}

fn spelled(weight: u16, italic: bool, between: &str) -> String {
    let (first, second) = words(weight);
    let between = if second.is_empty() { "" } else { between };
    match (first, italic) {
        ("Regular", true) => "Italic".to_owned(),
        (_, true) => format!("{first}{between}{second} Italic"),
        (_, false) => format!("{first}{between}{second}"),
    }
}

/// The styles that a font file names itself, with their weights.
fn named_styles(font: &FontRef<'_>) -> Vec<(u16, String)> {
    let name = |id| {
        let text = font.localized_strings(id).english_or_first()?;
        Some(text.chars().collect::<String>()).filter(|name| !name.is_empty())
    };
    let axes = font.axes();
    let weight_axis = axes.get_by_tag(Tag::new(b"wght")).map(|axis| axis.index());
    let instances = weight_axis.into_iter().flat_map(|axis| {
        font.named_instances().iter().filter_map(move |instance| {
            let weight = instance.user_coords().nth(axis)?.round() as u16;
            Some((weight, name(instance.subfamily_name_id())?))
        })
    });
    let mut styles: Vec<_> = instances.collect();
    if styles.is_empty() {
        let own =
            name(StringId::TYPOGRAPHIC_SUBFAMILY_NAME).or_else(|| name(StringId::SUBFAMILY_NAME));
        let weight = font.attributes().weight.value().round() as u16;
        styles.extend(own.map(|own| (weight, own)));
    }
    styles
}

/// The name in the files of the family: of the weight itself, or in a variable font of the nearest one, the heavier of
/// two; `fontVariations` says the rest. That is how Figma keeps the 365 texts of umcode in JetBrains Mono at 600.
fn name_in_files(font: &FontSpec, faces: &BTreeMap<String, FontFaceData>) -> Option<String> {
    let own = faces
        .values()
        .filter(|face| face.family.eq_ignore_ascii_case(&font.family));
    let styles = own.flat_map(|face| {
        FontRef::from_index(&face.bytes, face.face_index)
            .map(|font| named_styles(&font))
            .unwrap_or_default()
    });
    styles
        .filter(|(_, name)| infer_font_weight_and_italic(name).1 == font.italic)
        .min_by_key(|(weight, _)| (weight.abs_diff(font.weight), u16::MAX - weight))
        .map(|(_, name)| name)
}

/// The name of the style of `font`: the one it states, or else the one that belongs to its weight and slant.
pub(crate) fn font_style_name(
    font: &FontSpec,
    faces: &BTreeMap<String, FontFaceData>,
) -> StyleName {
    let sure = |name| StyleName {
        name,
        is_guess: false,
    };
    let is_plain = font.style.eq_ignore_ascii_case("regular");
    if !font.style.is_empty() && !(is_plain && (font.weight != 400 || font.italic)) {
        return sure(font.style.clone());
    }
    let known = SPELLINGS
        .iter()
        .find(|(family, _)| family.eq_ignore_ascii_case(font.family.trim()));
    if let Some((_, between)) = known {
        return sure(spelled(font.weight, font.italic, between));
    }
    if let Some(name) = name_in_files(font, faces) {
        return sure(name);
    }
    StyleName {
        name: spelled(font.weight, font.italic, ""),
        // Names of one word are the same in every font of the real files.
        is_guess: !words(font.weight).1.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};

    /// Family, style and weight of the texts in umcode, vesuvite, sds, carbon, material3 and dashstack, but for styles
    /// that name no weight: "Book", "Text" and "Solid".
    const REAL: &[(&str, &[(&str, u16)])] = &[
        ("Advent Pro", &[("Medium", 500)]),
        ("Arial", &[("Bold", 700), ("Regular", 400)]),
        ("Circular Std", &[("Medium", 500)]),
        (
            "DM Sans",
            &[
                ("Bold", 700),
                ("Medium", 500),
                ("Regular", 400),
                ("SemiBold", 600),
            ],
        ),
        ("Flow Circular", &[("Regular", 400)]),
        ("Geist", &[("Regular", 400)]),
        ("Gilroy", &[("Black", 900), ("Bold", 700), ("Medium", 500)]),
        (
            "Google Sans",
            &[("Bold", 700), ("Medium", 500), ("Regular", 400)],
        ),
        ("Google Sans Flex", &[("Medium", 500)]),
        (
            "Google Sans Text",
            &[("Bold", 700), ("Medium", 500), ("Regular", 400)],
        ),
        ("Google Symbols", &[("Regular", 400)]),
        (
            "IBM Plex Mono",
            &[("Light", 300), ("Medium", 500), ("Regular", 400)],
        ),
        (
            "IBM Plex Sans",
            &[
                ("Bold", 700),
                ("ExtraLight", 200),
                ("ExtraLight Italic", 200),
                ("Italic", 400),
                ("Light", 300),
                ("Medium", 500),
                ("Regular", 400),
                ("SemiBold", 600),
                ("Thin Italic", 100),
            ],
        ),
        (
            "IBM Plex Serif",
            &[("ExtraLight", 200), ("Light", 300), ("Regular", 400)],
        ),
        (
            "Inter",
            &[
                ("Black", 900),
                ("Bold", 700),
                ("Bold Italic", 700),
                ("Extra Bold", 800),
                ("Italic", 400),
                ("Light", 300),
                ("Light Italic", 300),
                ("Medium", 500),
                ("Regular", 400),
                ("Semi Bold", 600),
            ],
        ),
        (
            "JetBrains Mono",
            &[("Bold", 700), ("Medium", 500), ("Regular", 400)],
        ),
        (
            "Nunito Sans",
            &[
                ("Black", 900),
                ("Bold", 700),
                ("ExtraBold", 800),
                ("Regular", 400),
                ("SemiBold", 600),
            ],
        ),
        ("Poppins", &[("Regular", 400)]),
        ("Redacted", &[("Regular", 400)]),
        (
            "Roboto",
            &[
                ("Bold", 700),
                ("Medium", 500),
                ("Regular", 400),
                ("SemiBold", 600),
            ],
        ),
        ("Roboto Flex", &[("Regular", 400)]),
        (
            "Roboto Mono",
            &[
                ("Bold", 700),
                ("Bold Italic", 700),
                ("Italic", 400),
                ("Light", 300),
                ("Light Italic", 300),
                ("Medium", 500),
                ("Regular", 400),
            ],
        ),
        ("Saira", &[("Bold", 700)]),
        ("Whyte", &[("Regular", 400)]),
    ];

    fn spec(family: &str, weight: u16, italic: bool) -> FontSpec {
        FontSpec {
            family: family.to_owned(),
            style: "Regular".to_owned(),
            weight,
            italic,
        }
    }

    fn faces() -> BTreeMap<String, FontFaceData> {
        let face = |family: &str, bytes: &[u8]| FontFaceData {
            face_id: family.to_owned(),
            family: family.to_owned(),
            face_index: 0,
            bytes: bytes.to_vec(),
        };
        let faces = [
            face("Inter", INTER_FONT_TTF),
            face("JetBrains Mono", JETBRAINS_MONO_FONT_TTF),
        ];
        faces.map(|face| (face.face_id.clone(), face)).into()
    }

    #[test]
    fn every_style_of_the_real_files_has_its_name_with_and_without_the_font() {
        for faces in [BTreeMap::new(), faces()] {
            for (family, styles) in REAL {
                for (style, weight) in *styles {
                    let font = spec(family, *weight, style.contains("Italic"));
                    let found = font_style_name(&font, &faces);
                    assert_eq!(found.name, *style, "{family} {weight}");
                    assert!(!found.is_guess, "{family} {weight}");
                }
            }
        }
        let slanted = font_style_name(&spec("Inter", 600, true), &faces());
        assert_eq!(slanted.name, "Semi Bold Italic");
        let light = font_style_name(&spec("Inter", 200, false), &faces());
        assert_eq!(light.name, "Extra Light");
    }

    #[test]
    fn a_font_file_names_its_own_styles_and_the_nearest_stands_in() {
        let name = |weight| font_style_name(&spec("JetBrains Mono", weight, false), &faces()).name;
        assert_eq!(
            [200, 600, 800, 900].map(name),
            ["ExtraLight", "Bold", "ExtraBold", "ExtraBold"]
        );
    }

    #[test]
    fn a_name_of_two_words_in_an_unknown_font_is_a_guess_and_a_stated_one_stays() {
        let guess = font_style_name(&spec("Nowhere Sans", 600, true), &faces());
        assert_eq!((&guess.name[..], guess.is_guess), ("SemiBold Italic", true));
        assert!(!font_style_name(&spec("Nowhere Sans", 700, false), &faces()).is_guess);
        let stated = FontSpec {
            style: "SemiBold".to_owned(),
            ..spec("Inter", 600, false)
        };
        let stated = font_style_name(&stated, &faces());
        assert_eq!((&stated.name[..], stated.is_guess), ("SemiBold", false));
    }
}
