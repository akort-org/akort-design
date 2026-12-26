//! `layoutGrids` and `guides` of a frame, and `layoutGrids` of a style.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    GuideFrom, GuideKind, Guides, LayoutGuide, NodeRecord, Ruler, VariableType, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;

use super::blob_table::{GuidAllocator, rows_of};
use super::import_pass::ImportPurpose;
use super::node_import::NodeProjectionCtx;
use super::utf::{color_from_kiwi, color_to_kiwi, guid_from_kiwi, guid_to_kiwi};
use super::variables::{extract_alias_guid, make_variable_alias_data};

pub(super) const LAYOUT: &str = "layoutGrids";
pub(super) const RULERS: &str = "guides";
pub(super) const UNREADABLE: &str = "GuideUnreadable";
pub(super) const UNREADABLE_MESSAGE: &str = "a layout guide has a value that this version does not know, or a token of another library; the guides of the node are not in the text, but stay in the .fig file";

/// A count that means "as many as fit".
const AUTO: i32 = i32::MAX;
/// The words of the numbers of a guide and the fields for the tokens behind them.
const TOKENS: [(&str, &str); 4] = [
    ("count", "numSectionsVar"),
    ("offset", "offsetVar"),
    ("size", "sectionSizeVar"),
    ("gutter", "gutterSizeVar"),
];

type Fields = BTreeMap<String, KiwiValue>;
type TokenNames = BTreeMap<WireGuid, String>;
pub(super) type TokenGuids<'a> = &'a dyn Fn(&str) -> Option<(WireGuid, VariableType)>;

fn guide_from_kiwi(row: &KiwiValue, names: &TokenNames) -> Option<LayoutGuide> {
    let word = |field: &str| row.field(field)?.as_str();
    let number = |field: &str| {
        let number = row.field(field)?.as_f32();
        number.filter(|number| number.is_finite())
    };
    let kind = match (word("pattern")?, word("axis")?) {
        ("STRIPES", "X") => GuideKind::Columns,
        ("STRIPES", "Y") => GuideKind::Rows,
        ("GRID", "X") => GuideKind::Grid,
        _ => return None,
    };
    let from = GuideFrom::WORDS
        .iter()
        .find(|(_, _, name)| Some(*name) == word("type"));
    let mut tokens = BTreeMap::new();
    for (key, field) in TOKENS {
        if let Some(value) = row.field(field) {
            let token = names.get(&extract_alias_guid(value)?)?;
            tokens.insert(key.to_owned(), token.clone());
        }
    }
    let count = match row.field("numSections")?.as_i32()? {
        AUTO => None,
        count => Some(u32::try_from(count).ok()?),
    };
    Some(LayoutGuide {
        kind,
        from: from?.0,
        count,
        offset: number("offset")?,
        size: number("sectionSize")?,
        gutter: number("gutterSize")?,
        color: color_from_kiwi(row.field("color")?)?,
        visible: row.field("visible")?.as_bool()?,
        tokens,
    })
}

/// `None` if one of them says something that the language cannot.
pub(super) fn layout_guides(nc: &KiwiValue, names: &TokenNames) -> Option<Vec<LayoutGuide>> {
    let rows = rows_of(Some(nc), LAYOUT).iter();
    rows.map(|row| guide_from_kiwi(row, names)).collect()
}

fn rulers(nc: &KiwiValue) -> Option<Vec<Ruler>> {
    let ruler = |row: &KiwiValue| {
        let at = row.field("offset")?.as_f32().filter(|at| at.is_finite())?;
        Some(match row.field("axis")?.as_str()? {
            "X" => Ruler::X(at),
            "Y" => Ruler::Y(at),
            _ => return None,
        })
    };
    rows_of(Some(nc), RULERS).iter().map(ruler).collect()
}

fn read(nc: &KiwiValue, names: &TokenNames) -> (Guides, bool) {
    let (layout, rulers) = (layout_guides(nc, names), rulers(nc));
    let is_readable = layout.is_some() && rulers.is_some();
    let guides = Guides {
        layout: layout.unwrap_or_default(),
        rulers: rulers.unwrap_or_default(),
    };
    (guides, is_readable)
}

/// `None` for a picture, which shows none of them.
pub(super) fn from_node(nc: &KiwiValue, ctx: &NodeProjectionCtx<'_>) -> Option<Box<Guides>> {
    if ctx.purpose != ImportPurpose::Editable {
        return None;
    }
    let (guides, is_readable) = read(nc, ctx.var_guid_to_token);
    if !is_readable {
        let id = nc.field("guid").and_then(guid_from_kiwi);
        let id = id.map(|id| id.to_string());
        let mut diagnostics = ctx.diagnostics.borrow_mut();
        diagnostics.record(UNREADABLE, UNREADABLE_MESSAGE, id.as_deref());
    }
    (!guides.is_empty()).then(|| Box::new(guides))
}

fn guide_to_kiwi(own: &LayoutGuide, guids: TokenGuids<'_>) -> Result<KiwiValue, String> {
    let (axis, pattern) = match own.kind {
        GuideKind::Columns => ("X", "STRIPES"),
        GuideKind::Rows => ("Y", "STRIPES"),
        GuideKind::Grid => ("X", "GRID"),
    };
    let from = GuideFrom::WORDS.iter().find(|(from, ..)| *from == own.from);
    let from = from.map_or("STRETCH", |(_, _, name)| name);
    let count = own
        .count
        .map_or(AUTO, |count| i32::try_from(count).unwrap_or(AUTO));
    let mut row: Fields = [
        ("type", KiwiValue::enum_named(from)),
        ("axis", KiwiValue::enum_named(axis)),
        ("visible", KiwiValue::Bool(own.visible)),
        ("numSections", KiwiValue::Int(count)),
        ("offset", KiwiValue::Float(own.offset)),
        ("sectionSize", KiwiValue::Float(own.size)),
        ("gutterSize", KiwiValue::Float(own.gutter)),
        ("color", color_to_kiwi(own.color)),
        ("pattern", KiwiValue::enum_named(pattern)),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    for (key, field) in TOKENS {
        if let Some(token) = own.tokens.get(key) {
            let (guid, _) = guids(token).ok_or_else(|| {
                format!("`{key}` of a layout guide names the token `{token}`, which does not exist")
            })?;
            row.insert(field.to_owned(), make_variable_alias_data(guid, "FLOAT"));
        }
    }
    Ok(KiwiValue::Object(row))
}

/// Writes `own`; a list that the file states and that says the same, or that the language cannot say, stays as it is.
pub(super) fn write_layout(
    nc: &mut Fields,
    own: &[LayoutGuide],
    raw: Option<&KiwiValue>,
    names: &TokenNames,
    guids: TokenGuids<'_>,
) -> Result<(), String> {
    // The names of tokens in a split project are not those of the file.
    let same_token = |a: &str, b: &str| a == b || guids(a).is_some_and(|a| Some(a) == guids(b));
    let same = |a: &LayoutGuide, b: &LayoutGuide| {
        let mut tokens = a.tokens.iter().zip(&b.tokens);
        let same_tokens = a.tokens.len() == b.tokens.len()
            && tokens.all(|((at, a), (bt, b))| at == bt && same_token(a, b));
        let own = LayoutGuide {
            tokens: b.tokens.clone(),
            ..a.clone()
        };
        same_tokens && own == *b
    };
    let same = |stored: Vec<LayoutGuide>| {
        stored.len() == own.len() && stored.iter().zip(own).all(|(a, b)| same(a, b))
    };
    let stored = raw.filter(|raw| layout_guides(raw, names).is_none_or(same));
    let stored = stored.and_then(|raw| raw.field(LAYOUT));
    if let Some(stored) = stored.cloned() {
        nc.insert(LAYOUT.to_owned(), stored);
    } else if !own.is_empty() {
        let rows = own.iter().map(|guide| guide_to_kiwi(guide, guids));
        let rows = rows.collect::<Result<_, _>>()?;
        nc.insert(LAYOUT.to_owned(), KiwiValue::Array(rows));
    }
    Ok(())
}

pub(super) fn write_node(
    nc: &mut Fields,
    node: &NodeRecord,
    raw: Option<&KiwiValue>,
    names: &TokenNames,
    guids: TokenGuids<'_>,
    alloc: &mut GuidAllocator,
) -> DesignResult<()> {
    let none = Guides::default();
    let own = node.guides.as_deref().unwrap_or(&none);
    write_layout(nc, &own.layout, raw, names, guids).map_err(|why| {
        DesignError::Validation(format!("node `{}` ({}): {why}", node.name, node.id))
    })?;
    let stored = raw.filter(|raw| rulers(raw).is_none_or(|stored| stored == own.rulers));
    if let Some(stored) = stored.and_then(|raw| raw.field(RULERS)).cloned() {
        nc.insert(RULERS.to_owned(), stored);
        return Ok(());
    }
    let rows = own.rulers.iter().enumerate().map(|(index, ruler)| {
        let (axis, at) = match *ruler {
            Ruler::X(at) => ("X", at),
            Ruler::Y(at) => ("Y", at),
        };
        let guid = alloc.alloc_deterministic(&format!("ruler:{}:{index}", node.id), 4);
        let fields = [
            ("axis", KiwiValue::enum_named(axis)),
            ("offset", KiwiValue::Float(at)),
            ("guid", guid_to_kiwi(guid)),
        ];
        let fields = fields.map(|(name, value)| (name.to_owned(), value));
        KiwiValue::Object(fields.into())
    });
    let rows: Vec<KiwiValue> = rows.collect();
    if !rows.is_empty() {
        nc.insert(RULERS.to_owned(), KiwiValue::Array(rows));
    }
    Ok(())
}
