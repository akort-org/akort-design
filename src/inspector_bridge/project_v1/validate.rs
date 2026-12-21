use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use super::model::{
    InspectorFigRef, MAX_COORD, MAX_FIG_URL_BYTES, MAX_FONT_SIZE, MAX_ID_BYTES, MAX_NODE_ID_BYTES,
    MAX_TEXT_BYTES, MAX_TOKENS_PER_GROUP, MAX_TRAVERSAL_STEPS, SCHEMA_VERSION,
};
use super::styles::{
    is_forbidden_xml_char, is_hex_color, is_id, is_valid_asset_path, is_valid_name,
};
use crate::error::{DesignError, DesignResult};
use crate::limits::{MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES};

const FIELD_TYPE: u16 = 1 << 0;
const FIELD_ID: u16 = 1 << 1;
const FIELD_X: u16 = 1 << 2;
const FIELD_Y: u16 = 1 << 3;
const FIELD_WIDTH: u16 = 1 << 4;
const FIELD_HEIGHT: u16 = 1 << 5;
const FIELD_FILL: u16 = 1 << 6;
const FIELD_RADIUS: u16 = 1 << 7;
const FIELD_LAYOUT: u16 = 1 << 8;
const FIELD_GAP: u16 = 1 << 9;
const FIELD_PADDING: u16 = 1 << 10;
const FIELD_CHILDREN: u16 = 1 << 11;
const FIELD_TEXT: u16 = 1 << 12;
const FIELD_FONT_SIZE: u16 = 1 << 13;
const FIELD_ASSET: u16 = 1 << 14;

const ALLOWED_FRAME: u16 = FIELD_TYPE
    | FIELD_ID
    | FIELD_X
    | FIELD_Y
    | FIELD_WIDTH
    | FIELD_HEIGHT
    | FIELD_FILL
    | FIELD_RADIUS
    | FIELD_LAYOUT
    | FIELD_GAP
    | FIELD_PADDING
    | FIELD_CHILDREN;
const ALLOWED_RECT: u16 = FIELD_TYPE
    | FIELD_ID
    | FIELD_X
    | FIELD_Y
    | FIELD_WIDTH
    | FIELD_HEIGHT
    | FIELD_FILL
    | FIELD_RADIUS;
const ALLOWED_TEXT: u16 =
    FIELD_TYPE | FIELD_ID | FIELD_X | FIELD_Y | FIELD_TEXT | FIELD_FONT_SIZE | FIELD_FILL;
const ALLOWED_IMAGE: u16 =
    FIELD_TYPE | FIELD_ID | FIELD_X | FIELD_Y | FIELD_WIDTH | FIELD_HEIGHT | FIELD_ASSET;

const ROOT_KEYS: &[&str] = &["schema_version", "name", "tokens", "artboards", "fig"];
const TOKENS_KEYS: &[&str] = &["colors", "spacing", "font_sizes"];
const FIG_KEYS: &[&str] = &["file_key", "node_id", "url"];
const ARTBOARD_KEYS: &[&str] = &[
    "id", "name", "x", "y", "width", "height", "fill", "layout", "gap", "padding", "children",
];
const LAYER_FIELDS: [(u16, &str); 15] = [
    (FIELD_TYPE, "type"),
    (FIELD_ID, "id"),
    (FIELD_X, "x"),
    (FIELD_Y, "y"),
    (FIELD_WIDTH, "width"),
    (FIELD_HEIGHT, "height"),
    (FIELD_FILL, "fill"),
    (FIELD_RADIUS, "radius"),
    (FIELD_LAYOUT, "layout"),
    (FIELD_GAP, "gap"),
    (FIELD_PADDING, "padding"),
    (FIELD_CHILDREN, "children"),
    (FIELD_TEXT, "text"),
    (FIELD_FONT_SIZE, "font_size"),
    (FIELD_ASSET, "asset"),
];
const LAYER_FIELD_MAP: fn(&str) -> Option<(u16, &'static str)> =
    |v| LAYER_FIELDS.iter().copied().find(|&(_, n)| n == v);

macro_rules! reject_other {
    ($s:ident, $e:expr; $( $k:ident ),+ $(,)?) => { $( reject_other!(@arm $k, $s, $e); )+ };
    (@arm unit, $s:ident, $e:expr) => { fn visit_unit<E: de::Error>($s) -> Result<Self::Value, E> { Err($e) } };
    (@arm bool, $s:ident, $e:expr) => { fn visit_bool<E: de::Error>($s, _: bool) -> Result<Self::Value, E> { Err($e) } };
    (@arm i64, $s:ident, $e:expr) => { fn visit_i64<E: de::Error>($s, _: i64) -> Result<Self::Value, E> { Err($e) } };
    (@arm u64, $s:ident, $e:expr) => { fn visit_u64<E: de::Error>($s, _: u64) -> Result<Self::Value, E> { Err($e) } };
    (@arm f64, $s:ident, $e:expr) => { fn visit_f64<E: de::Error>($s, _: f64) -> Result<Self::Value, E> { Err($e) } };
    (@arm str, $s:ident, $e:expr) => { fn visit_str<E: de::Error>($s, _: &str) -> Result<Self::Value, E> { Err($e) } };
    (@arm seq, $s:ident, $e:expr) => { fn visit_seq<A: SeqAccess<'de>>($s, _: A) -> Result<Self::Value, A::Error> { Err($e) } };
    (@arm map, $s:ident, $e:expr) => { fn visit_map<A: MapAccess<'de>>($s, _: A) -> Result<Self::Value, A::Error> { Err($e) } };
}

struct ParseState {
    total_layers: usize,
    error: Option<DesignError>,
}

impl ParseState {
    fn fail_msg<E: de::Error>(&mut self, msg: impl Into<String>) -> E {
        let err = validation_err(msg);
        let text = err.to_string();
        if self.error.is_none() {
            self.error = Some(err);
        }
        E::custom(text)
    }
}

#[derive(Default)]
struct RawRoot {
    schema_version: Option<u32>,
    name: Option<String>,
    tokens: Option<RawTokens>,
    artboards: Option<Vec<RawLayer>>,
    fig: Option<RawFig>,
}
#[derive(Default)]
struct RawTokens {
    colors: Option<BTreeMap<String, String>>,
    spacing: Option<BTreeMap<String, f64>>,
    font_sizes: Option<BTreeMap<String, f64>>,
}
enum RawLayout {
    Valid(String),
    Invalid,
}
#[derive(Default)]
struct RawFig {
    file_key: Option<String>,
    node_id: Option<String>,
    url: Option<String>,
}

#[derive(Default)]
struct RawLayer {
    seen_fields: u16,
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    fill: Option<String>,
    radius: Option<f64>,
    layout: Option<RawLayout>,
    gap: Option<f64>,
    padding: Option<f64>,
    children: Vec<RawLayer>,
    text: Option<String>,
    font_size: Option<f64>,
    asset: Option<String>,
}

pub(super) fn validate_fig_ref(fig: &InspectorFigRef) -> DesignResult<()> {
    let key_ok = !fig.file_key.is_empty()
        && fig.file_key.len() <= MAX_ID_BYTES
        && fig
            .file_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if !key_ok {
        return Err(validation_err(
            "invalid design at fig: file_key must be 1-64 of [A-Za-z0-9_-]",
        ));
    }
    if let Some(node) = &fig.node_id {
        let ok = !node.is_empty()
            && node.len() <= MAX_NODE_ID_BYTES
            && node
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b';' | b'_' | b'-'));
        if !ok {
            return Err(validation_err(
                "invalid design at fig: node_id must be 1-32 of [A-Za-z0-9:;_-]",
            ));
        }
    }
    if let Some(url) = &fig.url {
        let host_ok =
            url.starts_with("https://www.figma.com/") || url.starts_with("https://figma.com/");
        let chars_ok = url.len() <= MAX_FIG_URL_BYTES
            && url
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\' | b'@'));
        if !(host_ok && chars_ok) {
            return Err(validation_err(
                "invalid design at fig: url must be an https://figma.com/ or https://www.figma.com/ link",
            ));
        }
    }
    Ok(())
}

pub fn validate_inspector_v1_json(bytes: &[u8]) -> DesignResult<()> {
    if bytes.len() > MAX_INSPECTOR_JSON_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_INSPECTOR_JSON_BYTES",
            actual: bytes.len() as u64,
            max: MAX_INSPECTOR_JSON_BYTES as u64,
        });
    }
    let mut state = ParseState {
        total_layers: 0,
        error: None,
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let root = MapSeed {
        state: &mut state,
        at: "root",
        nullable: false,
        handler: RootHandler,
    }
    .deserialize(&mut de)
    .and_then(|root| de.end().map(|()| root))
    .map_err(|err| {
        state
            .error
            .take()
            .unwrap_or_else(|| validation_err(format!("malformed design json: {err}")))
    })?
    .ok_or_else(|| validation_err("invalid design at root: expected an object"))?;
    validate_root(root)
}

trait MapHandler {
    type Value;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        map: A,
    ) -> Result<Self::Value, A::Error>;
}

struct MapSeed<'a, H> {
    state: &'a mut ParseState,
    at: &'a str,
    nullable: bool,
    handler: H,
}
impl<'de, H: MapHandler> DeserializeSeed<'de> for MapSeed<'_, H> {
    type Value = Option<H::Value>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de, H: MapHandler> Visitor<'de> for MapSeed<'_, H> {
    type Value = Option<H::Value>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        if self.nullable {
            Ok(None)
        } else {
            Err(self
                .state
                .fail_msg(format!("invalid design at {}: expected an object", self.at)))
        }
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.handler.handle_map(self.state, self.at, map).map(Some)
    }
    reject_other!(self, self.state.fail_msg(format!("invalid design at {}: expected an object", self.at));
        bool, i64, u64, f64, str, seq);
}

struct KeySeed<'a, F> {
    state: &'a mut ParseState,
    at: &'a str,
    parse: F,
}
impl<'de, T, F: FnOnce(&str) -> Option<T>> DeserializeSeed<'de> for KeySeed<'_, F> {
    type Value = T;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_identifier(self)
    }
}
impl<'de, T, F: FnOnce(&str) -> Option<T>> Visitor<'de> for KeySeed<'_, F> {
    type Value = T;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a known field name")
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        (self.parse)(v).ok_or_else(|| {
            self.state.fail_msg(format!(
                "invalid design at {}: unknown field `{v}`",
                self.at
            ))
        })
    }
}

enum Expect {
    Str(bool),
    Num(bool),
    SchemaVer,
    Layout,
}
enum Scalar {
    Null,
    Str(String),
    Num(f64),
    U32(u32),
    Invalid,
}
struct ScalarSeed<'a> {
    state: &'a mut ParseState,
    expect: Expect,
    err_msg: String,
}
impl<'de> DeserializeSeed<'de> for ScalarSeed<'_> {
    type Value = Scalar;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for ScalarSeed<'_> {
    type Value = Scalar;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a scalar value")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        match self.expect {
            Expect::Str(true) | Expect::Num(true) | Expect::Layout => Ok(Scalar::Null),
            Expect::SchemaVer => Ok(Scalar::Invalid),
            _ => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        match self.expect {
            Expect::SchemaVer | Expect::Layout => Ok(Scalar::Invalid),
            _ => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        match self.expect {
            Expect::Str(_) | Expect::Layout => Ok(Scalar::Str(v.to_owned())),
            Expect::SchemaVer => Ok(Scalar::Invalid),
            _ => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        match self.expect {
            Expect::Num(_) => Ok(Scalar::Num(v as f64)),
            Expect::SchemaVer => Ok(u32::try_from(v).map_or(Scalar::Invalid, Scalar::U32)),
            Expect::Layout => Ok(Scalar::Invalid),
            Expect::Str(_) => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        match self.expect {
            Expect::Num(_) => Ok(Scalar::Num(v as f64)),
            Expect::SchemaVer => Ok(u32::try_from(v).map_or(Scalar::Invalid, Scalar::U32)),
            Expect::Layout => Ok(Scalar::Invalid),
            Expect::Str(_) => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        match self.expect {
            Expect::Num(_) => Ok(Scalar::Num(v)),
            Expect::SchemaVer => Ok(
                if v.is_finite() && v.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&v) {
                    Scalar::U32(v as u32)
                } else {
                    Scalar::Invalid
                },
            ),
            Expect::Layout => Ok(Scalar::Invalid),
            Expect::Str(_) => Err(self.state.fail_msg(self.err_msg)),
        }
    }
    reject_other!(self, self.state.fail_msg(self.err_msg); seq, map);
}

fn next_key<'de, A: MapAccess<'de>>(
    map: &mut A,
    state: &mut ParseState,
    at: &str,
    allowed: &'static [&'static str],
) -> Result<Option<&'static str>, A::Error> {
    map.next_key_seed(KeySeed {
        state,
        at,
        parse: |v: &str| allowed.iter().copied().find(|&k| k == v),
    })
}
fn next_str<'de, A: MapAccess<'de>>(
    map: &mut A,
    state: &mut ParseState,
    at: &str,
    key: &str,
    nullable: bool,
) -> Result<Option<String>, A::Error> {
    match map.next_value_seed(ScalarSeed {
        state,
        expect: Expect::Str(nullable),
        err_msg: format!("invalid design at {at}: `{key}` must be a string"),
    })? {
        Scalar::Str(s) => Ok(Some(s)),
        _ => Ok(None),
    }
}
fn next_f64<'de, A: MapAccess<'de>>(
    map: &mut A,
    state: &mut ParseState,
    at: &str,
    key: &str,
    nullable: bool,
) -> Result<Option<f64>, A::Error> {
    match map.next_value_seed(ScalarSeed {
        state,
        expect: Expect::Num(nullable),
        err_msg: format!("invalid design at {at}: `{key}` must be a number"),
    })? {
        Scalar::Num(n) => Ok(Some(n)),
        _ => Ok(None),
    }
}
fn next_layout<'de, A: MapAccess<'de>>(
    map: &mut A,
    state: &mut ParseState,
    at: &str,
) -> Result<Option<RawLayout>, A::Error> {
    match map.next_value_seed(ScalarSeed {
        state,
        expect: Expect::Layout,
        err_msg: format!("invalid design at {at}: layout must be \"row\" or \"column\""),
    })? {
        Scalar::Null => Ok(None),
        Scalar::Str(s) => Ok(Some(RawLayout::Valid(s))),
        _ => Ok(Some(RawLayout::Invalid)),
    }
}
fn next_map<'de, A: MapAccess<'de>, H: MapHandler>(
    map: &mut A,
    state: &mut ParseState,
    at: &str,
    nullable: bool,
    handler: H,
) -> Result<Option<H::Value>, A::Error> {
    map.next_value_seed(MapSeed {
        state,
        at,
        nullable,
        handler,
    })
}

struct RootHandler;
impl MapHandler for RootHandler {
    type Value = RawRoot;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut root = RawRoot::default();
        while let Some(key) = next_key(&mut map, state, at, ROOT_KEYS)? {
            match key {
                "schema_version" => {
                    let val = map.next_value_seed(ScalarSeed {
                        state,
                        expect: Expect::SchemaVer,
                        err_msg: "invalid design at root: missing or invalid schema_version"
                            .to_owned(),
                    })?;
                    root.schema_version = match val {
                        Scalar::U32(v) => Some(v),
                        _ => None,
                    };
                }
                "name" => root.name = next_str(&mut map, state, at, "name", true)?,
                "tokens" => {
                    root.tokens = next_map(&mut map, state, "tokens", false, TokensHandler)?
                }
                "artboards" => root.artboards = Some(map.next_value_seed(ArtboardsSeed { state })?),
                "fig" => root.fig = next_map(&mut map, state, "fig", true, FigHandler)?,
                _ => unreachable!(),
            }
        }
        Ok(root)
    }
}

struct TokensHandler;
impl MapHandler for TokensHandler {
    type Value = RawTokens;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut tokens = RawTokens::default();
        while let Some(key) = next_key(&mut map, state, at, TOKENS_KEYS)? {
            match key {
                "colors" => {
                    tokens.colors =
                        next_map(&mut map, state, "tokens.colors", false, TokenColorHandler)?
                }
                "spacing" => {
                    tokens.spacing = next_map(
                        &mut map,
                        state,
                        "tokens.spacing",
                        false,
                        TokenNumHandler("spacing"),
                    )?
                }
                "font_sizes" => {
                    tokens.font_sizes = next_map(
                        &mut map,
                        state,
                        "tokens.font_sizes",
                        false,
                        TokenNumHandler("font_sizes"),
                    )?
                }
                _ => unreachable!(),
            }
        }
        Ok(tokens)
    }
}

struct TokenColorHandler;
impl MapHandler for TokenColorHandler {
    type Value = BTreeMap<String, String>;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut items = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if !items.contains_key(&key) && items.len() >= MAX_TOKENS_PER_GROUP {
                return Err(state.fail_msg(format!(
                    "invalid design at {at}: exceeds {MAX_TOKENS_PER_GROUP} tokens"
                )));
            }
            if let Scalar::Str(val) = map.next_value_seed(ScalarSeed {
                state,
                expect: Expect::Str(false),
                err_msg: format!("invalid design at {at}.{key}: must be a string"),
            })? {
                items.insert(key, val);
            }
        }
        Ok(items)
    }
}

struct TokenNumHandler(&'static str);
impl MapHandler for TokenNumHandler {
    type Value = BTreeMap<String, f64>;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut items = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if !items.contains_key(&key) && items.len() >= MAX_TOKENS_PER_GROUP {
                return Err(state.fail_msg(format!(
                    "invalid design at {at}: exceeds {MAX_TOKENS_PER_GROUP} tokens"
                )));
            }
            if !is_id(&key) {
                return Err(state.fail_msg(format!(
                    "invalid design at tokens.{}.{key}: bad token key",
                    self.0
                )));
            }
            if let Scalar::Num(val) = map.next_value_seed(ScalarSeed {
                state,
                expect: Expect::Num(false),
                err_msg: format!("invalid design at {at}.{key}: must be a number"),
            })? {
                items.insert(key, val);
            }
        }
        Ok(items)
    }
}

struct FigHandler;
impl MapHandler for FigHandler {
    type Value = RawFig;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut fig = RawFig::default();
        while let Some(key) = next_key(&mut map, state, at, FIG_KEYS)? {
            match key {
                "file_key" => fig.file_key = next_str(&mut map, state, at, "file_key", false)?,
                "node_id" => fig.node_id = next_str(&mut map, state, at, "node_id", true)?,
                "url" => fig.url = next_str(&mut map, state, at, "url", true)?,
                _ => unreachable!(),
            }
        }
        Ok(fig)
    }
}

struct RejectElemSeed<'a> {
    state: &'a mut ParseState,
    msg: String,
}
impl<'de> DeserializeSeed<'de> for RejectElemSeed<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
        Err(self.state.fail_msg(self.msg))
    }
}

struct ArtboardsSeed<'a> {
    state: &'a mut ParseState,
}
impl<'de> DeserializeSeed<'de> for ArtboardsSeed<'_> {
    type Value = Vec<RawLayer>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for ArtboardsSeed<'_> {
    type Value = Vec<RawLayer>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of artboards")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while items.len() < MAX_ARTBOARDS {
            let at = format!("artboards[{}]", items.len());
            let Some(Some(item)) = seq.next_element_seed(MapSeed {
                state: self.state,
                at: &at,
                nullable: false,
                handler: ArtboardHandler,
            })?
            else {
                return Ok(items);
            };
            items.push(item);
        }
        let _ = seq.next_element_seed(RejectElemSeed {
            state: self.state,
            msg: format!("invalid design at artboards: exceeds {MAX_ARTBOARDS} artboards"),
        })?;
        Ok(items)
    }
    reject_other!(self, self.state.fail_msg("invalid design at root: `artboards` must be an array");
        unit, bool, i64, u64, f64, str, map);
}

fn read_node_field<'de, A: MapAccess<'de>>(
    l: &mut RawLayer,
    bit: u16,
    key: &str,
    map: &mut A,
    state: &mut ParseState,
    at: &str,
    child_depth: usize,
) -> Result<(), A::Error> {
    match bit {
        FIELD_TYPE => l.kind = next_str(map, state, at, key, false)?,
        FIELD_ID => l.id = next_str(map, state, at, key, false)?,
        FIELD_X => l.x = next_f64(map, state, at, key, true)?,
        FIELD_Y => l.y = next_f64(map, state, at, key, true)?,
        FIELD_WIDTH => l.width = next_f64(map, state, at, key, false)?,
        FIELD_HEIGHT => l.height = next_f64(map, state, at, key, false)?,
        FIELD_FILL => l.fill = next_str(map, state, at, key, true)?,
        FIELD_RADIUS => l.radius = next_f64(map, state, at, key, true)?,
        FIELD_LAYOUT => l.layout = next_layout(map, state, at)?,
        FIELD_GAP => l.gap = next_f64(map, state, at, key, true)?,
        FIELD_PADDING => l.padding = next_f64(map, state, at, key, true)?,
        FIELD_CHILDREN => {
            if !l.children.is_empty() {
                state.total_layers = state
                    .total_layers
                    .saturating_sub(count_raw_layers(&l.children));
            }
            l.children = map.next_value_seed(ChildrenSeed {
                state,
                depth: child_depth,
                at,
            })?;
        }
        FIELD_TEXT => l.text = next_str(map, state, at, key, false)?,
        FIELD_FONT_SIZE => l.font_size = next_f64(map, state, at, key, false)?,
        FIELD_ASSET => l.asset = next_str(map, state, at, key, false)?,
        _ => unreachable!(),
    }
    Ok(())
}

struct ArtboardHandler;
impl MapHandler for ArtboardHandler {
    type Value = RawLayer;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut ab = RawLayer::default();
        while let Some(key) = next_key(&mut map, state, at, ARTBOARD_KEYS)? {
            if key == "name" {
                ab.name = next_str(&mut map, state, at, "name", true)?;
            } else if let Some((bit, _)) = LAYER_FIELD_MAP(key) {
                read_node_field(&mut ab, bit, key, &mut map, state, at, 1)?;
            }
        }
        Ok(ab)
    }
}

struct ChildrenSeed<'a> {
    state: &'a mut ParseState,
    depth: usize,
    at: &'a str,
}
impl<'de> DeserializeSeed<'de> for ChildrenSeed<'_> {
    type Value = Vec<RawLayer>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for ChildrenSeed<'_> {
    type Value = Vec<RawLayer>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of layers or null")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        loop {
            let item_at = format!("{}.children[{}]", self.at, items.len());
            let Some(item) = seq.next_element_seed(LayerElemSeed {
                state: self.state,
                depth: self.depth,
                at: &item_at,
            })?
            else {
                return Ok(items);
            };
            items.push(item);
        }
    }
    reject_other!(self, self.state.fail_msg(format!("invalid design at {}: children must be an array", self.at));
        bool, i64, u64, f64, str, map);
}

struct LayerElemSeed<'a> {
    state: &'a mut ParseState,
    depth: usize,
    at: &'a str,
}
impl<'de> DeserializeSeed<'de> for LayerElemSeed<'_> {
    type Value = RawLayer;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.depth > MAX_INSPECTOR_DEPTH {
            return Err(self.state.fail_msg(format!(
                "invalid design at {}: depth exceeds {MAX_INSPECTOR_DEPTH}",
                self.at
            )));
        }
        self.state.total_layers += 1;
        if self.state.total_layers > MAX_NODES {
            return Err(self.state.fail_msg(format!(
                "invalid design at {}: total layers exceed {MAX_NODES}",
                self.at
            )));
        }
        match (MapSeed {
            state: self.state,
            at: self.at,
            nullable: false,
            handler: LayerHandler { depth: self.depth },
        })
        .deserialize(d)?
        {
            Some(layer) => Ok(layer),
            None => Err(self
                .state
                .fail_msg(format!("invalid design at {}: expected an object", self.at))),
        }
    }
}

struct LayerHandler {
    depth: usize,
}
impl MapHandler for LayerHandler {
    type Value = RawLayer;
    fn handle_map<'de, A: MapAccess<'de>>(
        self,
        state: &mut ParseState,
        at: &str,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut l = RawLayer::default();
        while let Some((bit, key)) = map.next_key_seed(KeySeed {
            state,
            at,
            parse: LAYER_FIELD_MAP,
        })? {
            l.seen_fields |= bit;
            read_node_field(&mut l, bit, key, &mut map, state, at, self.depth + 1)?;
        }
        Ok(l)
    }
}

#[path = "validate_checks.rs"]
mod checks;
use checks::validate_root;

fn validation_err(message: impl Into<String>) -> DesignError {
    DesignError::Validation(message.into())
}

fn count_raw_layers(roots: &[RawLayer]) -> usize {
    let (mut count, mut stack) = (0usize, vec![roots]);
    while let Some(items) = stack.pop() {
        count += items.len();
        for item in items {
            if !item.children.is_empty() {
                stack.push(&item.children);
            }
        }
    }
    count
}
