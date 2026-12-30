//! Reads one record in a single walk: what it is, and which nodes, blobs and resources it refers to.
use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::WireGuid;
use crate::kiwi::convert::internal_components::MasterKind;
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, MAX_KIWI_ARRAY_LEN, SchemaIndex, SchemaView,
    check_kiwi_depth, push_budgeted, skip_field, walk_def_fields,
};
use crate::kiwi::stream::is_known_blob_index_field;
use crate::kiwi::wire::{ByteReader, reserve_additional};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::{RecordClass, SkeletonBuilder, codec};

/// Fields below which no GUID is followed: paths, history, interactions, and resources that are kept anyway.
const UNFOLLOWED_FIELDS: &[&str] = &[
    "guidPath",
    "prototypeInteractions",
    "derivedTextData",
    "pluginData",
    "detachedSymbolId",
    "overrideKey",
    "ancestorPathBeforeDeletion",
    "publishID",
    "libraryMoveHistory",
    "variableSetID",
];

/// The fields `project_node_record_from_nc` turns into `style_refs`.
const STYLE_FIELDS: &[&str] = &[
    "styleIdForFill",
    "styleIdForStrokeFill",
    "styleIdForText",
    "styleIdForEffect",
    "styleIdForGrid",
    "inheritFillStyleID",
    "inheritFillStyleIDForStroke",
    "inheritTextStyleID",
    "inheritEffectStyleID",
    "inheritGridStyleID",
];

/// The types that are drawn from size, radii and arc; their own outlines serve only for dashes and smoothed corners.
///
/// Every other type keeps its outlines, also one this list merely misses.
const PLAIN_SHAPES: [&str; 9] = [
    "FRAME",
    "SECTION",
    "GROUP",
    "RECTANGLE",
    "ROUNDED_RECTANGLE",
    "ELLIPSE",
    "LINE",
    "SYMBOL",
    "INSTANCE",
];

/// What a field means for the GUIDs and blobs below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Plain,
    /// One of [`UNFOLLOWED_FIELDS`].
    Unfollowed,
    /// The variable a value is bound to; variables are always kept, so it is not followed either.
    Alias,
    /// `colorVar`, which binds only in a fill, a stroke or an effect.
    PaintToken,
    /// The paints and effects of the node.
    Paints,
    VariableBindings,
    /// One of [`STYLE_FIELDS`].
    Style,
    /// Followed, but its paints are not those of the node.
    Unbound,
    /// `derivedSymbolData`: like [`Self::Unbound`], and no fill outline in it is ever drawn.
    ///
    /// Its stroke outlines are drawn where the layer is dashed or smoothed, as another record states, so all are kept.
    Derived,
    FillGeometry,
    StrokeGeometry,
    /// `Effect.type`.
    EffectType,
}

impl Role {
    fn of(def_name: &str, field_name: &str) -> Self {
        match field_name {
            name if UNFOLLOWED_FIELDS.contains(&name) => Self::Unfollowed,
            "alias" => Self::Alias,
            "colorVar" => Self::PaintToken,
            "type" if def_name == "Effect" => Self::EffectType,
            _ if def_name != "NodeChange" => Self::Plain,
            "fillPaints" | "strokePaints" | "effects" => Self::Paints,
            "variableConsumptionMap" | "parameterConsumptionMap" => Self::VariableBindings,
            "vectorData" => Self::Unbound,
            "derivedSymbolData" => Self::Derived,
            "fillGeometry" => Self::FillGeometry,
            "strokeGeometry" => Self::StrokeGeometry,
            name if STYLE_FIELDS.contains(&name) => Self::Style,
            _ => Self::Plain,
        }
    }
}

/// How the GUIDs at one place in a record count.
#[derive(Debug, Clone, Copy)]
struct Context {
    /// Directly in the record, not in an override or a text run.
    top: bool,
    follow: bool,
    unbound: bool,
    in_paints: bool,
    /// An `alias` below binds the node.
    in_value: bool,
    /// Every GUID below is a variable or style that the node uses.
    binds: bool,
    /// In `derivedSymbolData`.
    derived: bool,
}

impl Context {
    const RECORD: Self = Self {
        top: true,
        follow: true,
        unbound: false,
        in_paints: false,
        in_value: false,
        binds: false,
        derived: false,
    };

    fn enter(self, role: Role) -> Self {
        let inner = Self { top: false, ..self };
        match role {
            Role::Plain | Role::FillGeometry | Role::StrokeGeometry | Role::EffectType => inner,
            Role::Unfollowed => Self {
                follow: false,
                unbound: true,
                in_paints: false,
                in_value: false,
                ..inner
            },
            Role::Alias => Self {
                follow: false,
                binds: self.in_value,
                ..inner
            },
            Role::PaintToken => Self {
                in_value: self.in_paints,
                ..inner
            },
            Role::Paints => Self {
                in_paints: !self.unbound,
                ..inner
            },
            Role::VariableBindings => Self {
                in_value: self.top,
                ..inner
            },
            Role::Style => Self {
                binds: self.top,
                ..inner
            },
            Role::Unbound => Self {
                unbound: true,
                ..inner
            },
            Role::Derived => Self {
                unbound: true,
                derived: true,
                ..inner
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FieldPlan {
    role: Role,
    is_guid: bool,
    is_blob: bool,
    /// The field is or contains a GUID.
    has_guids: bool,
    /// The field is or contains a blob index.
    has_blobs: bool,
    /// The field is or contains the type of an effect.
    has_effects: bool,
    /// Position in `KiwiSchema::defs` of the struct or message the field holds.
    child: usize,
}

/// The fields of a record that describe the record itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadPart {
    Content,
    Guid,
    Parent,
    Type,
    Phase,
    StyleType,
    InternalOnly,
    StateGroup,
    PluginData,
    DashPattern,
    CornerRadius,
    CornerSmoothing,
}

/// What to do with every field of the schema, so that no name is compared while records are walked.
#[derive(Debug)]
pub(super) struct RecordPlan {
    defs: Vec<Vec<FieldPlan>>,
    /// Position of `NodeChange` in `defs`.
    record: usize,
    /// One entry per field of `NodeChange`.
    head: Vec<HeadPart>,
    document: Option<u32>,
    canvas: Option<u32>,
    variable_set: Option<u32>,
    variable: Option<u32>,
    symbol: Option<u32>,
    frame: Option<u32>,
    styles: [Option<u32>; 4],
    plain_shapes: [Option<u32>; PLAIN_SHAPES.len()],
    background_blur: Option<u32>,
    glass: Option<u32>,
    pub(super) removed: Option<u32>,
}

fn type_name(field: &KiwiField) -> Option<&str> {
    match &field.field_type {
        Some(KiwiFieldType::Named(name)) => Some(name),
        _ => None,
    }
}

/// Position of the struct or message that `field` holds.
fn child_def(schema: &KiwiSchema, field: &KiwiField) -> Option<usize> {
    let at = *schema.defs_by_name.get(type_name(field)?)?;
    (schema.defs[at].kind != KiwiDefKind::Enum).then_some(at)
}

impl RecordPlan {
    pub(super) fn new(schema: &KiwiSchema) -> DesignResult<Self> {
        let is_guid = |field: &KiwiField| type_name(field) == Some("GUID");
        let count = schema.defs.len();
        let (mut guids, mut blobs) = (vec![false; count], vec![false; count]);
        let mut effects = vec![false; count];
        let is_effect_type = |def_name: &str, field: &KiwiField| {
            Role::of(def_name, &field.name) == Role::EffectType
                && !field.is_array
                && type_name(field)
                    .and_then(|name| schema.definition(name).ok())
                    .is_some_and(|def| def.kind == KiwiDefKind::Enum)
        };
        let mut changed = true;
        while changed {
            changed = false;
            for (at, def) in schema.defs.iter().enumerate() {
                if def.kind == KiwiDefKind::Enum {
                    continue;
                }
                for field in &def.fields {
                    let child = child_def(schema, field);
                    let has_guids = is_guid(field) || child.is_some_and(|c| guids[c]);
                    let has_blobs = is_known_blob_index_field(&def.name, field)
                        || child.is_some_and(|c| blobs[c]);
                    let has_effects =
                        is_effect_type(&def.name, field) || child.is_some_and(|c| effects[c]);
                    changed |= (has_guids && !guids[at])
                        || (has_blobs && !blobs[at])
                        || (has_effects && !effects[at]);
                    guids[at] |= has_guids;
                    blobs[at] |= has_blobs;
                    effects[at] |= has_effects;
                }
            }
        }
        let defs = schema.defs.iter().map(|def| {
            let fields = def.fields.iter().map(|field| {
                let child = child_def(schema, field);
                let is_guid = is_guid(field) && child.is_some();
                let is_blob = is_known_blob_index_field(&def.name, field);
                FieldPlan {
                    role: Role::of(&def.name, &field.name),
                    is_guid,
                    is_blob,
                    has_guids: is_guid || child.is_some_and(|c| guids[c]),
                    has_blobs: is_blob || child.is_some_and(|c| blobs[c]),
                    has_effects: is_effect_type(&def.name, field)
                        || child.is_some_and(|c| effects[c]),
                    child: child.unwrap_or_default(),
                }
            });
            fields.collect::<Vec<_>>()
        });
        let record = schema.definition("NodeChange")?;
        let enum_id = |field: &str, variant: &str| {
            let name = type_name(schema.field_of("NodeChange", field)?)?;
            schema.enum_value(name, variant)
        };
        Ok(Self {
            defs: defs.collect(),
            record: schema.defs_by_name["NodeChange"],
            head: record
                .fields
                .iter()
                .map(|field| HeadPart::of(schema, field))
                .collect(),
            document: enum_id("type", "DOCUMENT"),
            canvas: enum_id("type", "CANVAS"),
            variable_set: enum_id("type", "VARIABLE_SET"),
            variable: enum_id("type", "VARIABLE"),
            symbol: enum_id("type", "SYMBOL"),
            frame: enum_id("type", "FRAME"),
            styles: ["FILL", "TEXT", "EFFECT", "GRID"].map(|style| enum_id("styleType", style)),
            plain_shapes: PLAIN_SHAPES.map(|shape| enum_id("type", shape)),
            background_blur: schema
                .field_of("Effect", "type")
                .and_then(type_name)
                .and_then(|name| schema.enum_value(name, "BACKGROUND_BLUR")),
            glass: schema
                .field_of("Effect", "type")
                .and_then(type_name)
                .and_then(|name| schema.enum_value(name, "GLASS")),
            removed: enum_id("phase", "REMOVED"),
        })
    }

    /// Upper bound of the heap bytes that [`Self::new`] keeps for `schema`.
    pub(super) fn estimated_bytes(schema: &KiwiSchema) -> usize {
        schema.defs.iter().fold(0, |total: usize, def| {
            let per_field = size_of::<FieldPlan>() + size_of::<HeadPart>();
            total
                .saturating_add(size_of::<Vec<FieldPlan>>())
                .saturating_add(def.fields.len().saturating_mul(per_field))
        })
    }

    /// Sorts a record in the order of pass 1.
    pub(super) fn class_of(&self, head: &Head) -> RecordClass {
        let is = |id: Option<u32>| id.is_some() && head.node_type == id;
        if head.guid.is_none() {
            RecordClass::Other
        } else if is(self.document) {
            RecordClass::Document
        } else if is(self.canvas) && head.internal_only {
            RecordClass::InternalCanvas
        } else if is(self.variable_set) {
            RecordClass::VariableSet
        } else if is(self.variable) {
            RecordClass::Variable
        } else if head.style_type.is_some() && self.styles.contains(&head.style_type) {
            RecordClass::Style
        } else if is(self.canvas) {
            RecordClass::Canvas
        } else {
            RecordClass::Scene
        }
    }

    /// The same answer as `MasterKind::from_nc`.
    pub(super) fn master_kind(&self, head: &Head) -> Option<MasterKind> {
        head.node_type?;
        if head.node_type == self.symbol {
            Some(MasterKind::Component)
        } else if head.node_type == self.frame && head.state_group {
            Some(MasterKind::ComponentSet)
        } else {
            None
        }
    }
}

impl HeadPart {
    fn of(schema: &KiwiSchema, field: &KiwiField) -> Self {
        let is_enum = type_name(field)
            .and_then(|name| schema.definition(name).ok())
            .is_some_and(|def| def.kind == KiwiDefKind::Enum);
        let is_bool = matches!(field.field_type, Some(KiwiFieldType::Bool));
        let is_float = matches!(field.field_type, Some(KiwiFieldType::Float));
        match field.name.as_str() {
            "pluginData" => Self::PluginData,
            "dashPattern" if field.is_array => Self::DashPattern,
            _ if field.is_array => Self::Content,
            "guid" if child_def(schema, field).is_some() => Self::Guid,
            "parentIndex" if child_def(schema, field).is_some() => Self::Parent,
            "type" if is_enum => Self::Type,
            "phase" if is_enum => Self::Phase,
            "styleType" if is_enum => Self::StyleType,
            "internalOnly" if is_bool => Self::InternalOnly,
            "isStateGroup" if is_bool => Self::StateGroup,
            "cornerSmoothing" if is_float => Self::CornerSmoothing,
            "cornerRadius"
            | "rectangleTopLeftCornerRadius"
            | "rectangleTopRightCornerRadius"
            | "rectangleBottomRightCornerRadius"
            | "rectangleBottomLeftCornerRadius"
                if is_float =>
            {
                Self::CornerRadius
            }
            _ => Self::Content,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Head {
    pub(super) guid: Option<WireGuid>,
    pub(super) parent: Option<WireGuid>,
    node_type: Option<u32>,
    pub(super) phase: Option<u32>,
    style_type: Option<u32>,
    internal_only: bool,
    state_group: bool,
    pub(super) has_plugin_data: bool,
    has_dashes: bool,
    has_radius: bool,
    has_smoothing: bool,
    pub(super) blurs_backdrop: bool,
}

type DefOf<'i, 's> = <&'i SchemaIndex<'s> as SchemaView<'s>>::Def;
type FieldOf<'i, 's> = <&'i SchemaIndex<'s> as SchemaView<'s>>::Field;

fn target_of<'i, 's>(
    index: &'i SchemaIndex<'s>,
    field: FieldOf<'i, 's>,
) -> DesignResult<DefOf<'i, 's>> {
    let kiwi = index.kiwi_field(field);
    let name = type_name(kiwi)
        .ok_or_else(|| codec(format!("field `{}` does not hold a definition", kiwi.name)))?;
    index.target(field, name)
}

fn read_guid<'i, 's>(
    index: &'i SchemaIndex<'s>,
    field: FieldOf<'i, 's>,
    r: &mut ByteReader<'_>,
) -> DesignResult<WireGuid> {
    let mut guid = WireGuid::default();
    walk_def_fields(index, target_of(index, field)?, r, |_, part, r| {
        let kiwi = index.kiwi_field(part);
        let is_uint = !kiwi.is_array && matches!(kiwi.field_type, Some(KiwiFieldType::Uint));
        match kiwi.name.as_str() {
            "sessionID" if is_uint => guid.session_id = r.read_var_uint()?,
            "localID" if is_uint => guid.local_id = r.read_var_uint()?,
            _ => skip_field(index, part, r, 1)?,
        }
        Ok(())
    })?;
    Ok(guid)
}

/// Reads the length of an array field; any other field is one element.
fn element_count(field: &KiwiField, r: &mut ByteReader<'_>) -> DesignResult<usize> {
    if !field.is_array {
        return Ok(1);
    }
    let len = r.read_var_uint()? as usize;
    if len > MAX_KIWI_ARRAY_LEN {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_ARRAY_LEN",
            actual: len as u64,
            max: MAX_KIWI_ARRAY_LEN as u64,
        });
    }
    if len > r.remaining() {
        return Err(codec(format!(
            "array `{}` len {len} > remaining {}",
            field.name,
            r.remaining()
        )));
    }
    Ok(len)
}

/// Collects the references of one record.
struct RefWalker<'a, 'i, 's> {
    index: &'i SchemaIndex<'s>,
    plan: &'a RecordPlan,
    refs: &'a mut Vec<WireGuid>,
    blob_refs: &'a mut Vec<u32>,
    budget: &'a RequestMemoryBudget,
    reservation: &'a mut MemoryReservation,
    binds: bool,
    blurs_backdrop: bool,
    /// Where `blob_refs` holds the record's own `fillGeometry` and `strokeGeometry`.
    fill_outlines: Range<usize>,
    stroke_outlines: Range<usize>,
}

impl<'i, 's> RefWalker<'_, 'i, 's> {
    fn walk(
        &mut self,
        def: DefOf<'i, 's>,
        def_at: usize,
        context: Context,
        depth: usize,
        r: &mut ByteReader<'_>,
    ) -> DesignResult<()> {
        check_kiwi_depth(depth)?;
        let (index, plan) = (self.index, self.plan);
        walk_def_fields(index, def, r, |_, field, r| {
            let field_plan = plan.defs[def_at][field.position];
            self.field(field, field_plan, context, depth, r)
        })
    }

    fn field(
        &mut self,
        field: FieldOf<'i, 's>,
        plan: FieldPlan,
        context: Context,
        depth: usize,
        r: &mut ByteReader<'_>,
    ) -> DesignResult<()> {
        let index = self.index;
        let (is_own, first_blob) = (context.top, self.blob_refs.len());
        if context.derived && plan.role == Role::FillGeometry {
            return skip_field(index, field, r, depth);
        }
        let context = context.enter(plan.role);
        let needs_guids = context.follow || context.in_value || context.binds;
        let has_effects = plan.has_effects && context.follow;
        if !plan.has_blobs && !has_effects && !(plan.has_guids && needs_guids) {
            return skip_field(index, field, r, depth);
        }
        if plan.role == Role::EffectType && has_effects {
            let kind = Some(r.read_var_uint()?);
            self.blurs_backdrop |= kind == self.plan.background_blur || kind == self.plan.glass;
            return Ok(());
        }
        let kiwi = index.kiwi_field(field);
        let count = element_count(kiwi, r)?;
        if plan.is_blob {
            for _ in 0..count {
                self.blob_index(kiwi, r)?;
            }
        } else if plan.is_guid {
            for _ in 0..count {
                let guid = read_guid(index, field, r)?;
                self.guid(guid, context)?;
            }
        } else {
            let def = target_of(index, field)?;
            for _ in 0..count {
                self.walk(def, plan.child, context, depth + 1, r)?;
            }
        }
        if is_own {
            let blobs = first_blob..self.blob_refs.len();
            match plan.role {
                Role::FillGeometry => self.fill_outlines = blobs,
                Role::StrokeGeometry => self.stroke_outlines = blobs,
                _ => {}
            }
        }
        Ok(())
    }

    fn guid(&mut self, guid: WireGuid, context: Context) -> DesignResult<()> {
        if guid == WireGuid::new(u32::MAX, u32::MAX) {
            return Ok(());
        }
        self.binds |= context.binds;
        if !context.follow {
            return Ok(());
        }
        push_budgeted(self.refs, guid, usize::MAX, self.budget, self.reservation)
    }

    /// A value that is no `u32` cannot name a blob.
    fn blob_index(&mut self, field: &KiwiField, r: &mut ByteReader<'_>) -> DesignResult<()> {
        let index = match field.field_type {
            Some(KiwiFieldType::Int) => u32::try_from(r.read_var_int()?).ok(),
            Some(KiwiFieldType::Uint64) => u32::try_from(r.read_var_uint64()?).ok(),
            Some(KiwiFieldType::Int64) => u32::try_from(r.read_var_int64()?).ok(),
            _ => Some(r.read_var_uint()?),
        };
        let Some(index) = index else {
            return Ok(());
        };
        push_budgeted(
            self.blob_refs,
            index,
            usize::MAX,
            self.budget,
            self.reservation,
        )
    }
}

fn push_str_budgeted(
    out: &mut String,
    text: &str,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let needed = out.len().saturating_add(text.len());
    if needed > out.capacity() {
        let capacity = out.capacity().saturating_mul(2).max(needed);
        reserve_additional(budget, reservation, capacity - out.capacity())?;
        out.reserve_exact(capacity - out.len());
    }
    out.push_str(text);
    Ok(())
}

impl SkeletonBuilder<'_> {
    /// Reads the head of one record, and its references and position into the shared lists.
    pub(super) fn scan(&mut self, bytes: &[u8]) -> DesignResult<(Head, bool)> {
        let (index, plan, budget) = (&self.index, &self.plan, self.budget);
        let first_byte = self.positions.len();
        let positions = &mut self.positions;
        let mut position_res = budget.try_reserve(0)?;
        let mut walker = RefWalker {
            index,
            plan,
            refs: &mut self.refs,
            blob_refs: &mut self.blob_refs,
            budget,
            reservation: &mut self.reservation,
            binds: false,
            blurs_backdrop: false,
            fill_outlines: 0..0,
            stroke_outlines: 0..0,
        };
        let mut head = Head::default();
        let mut reader = ByteReader::new(bytes);
        let record = index.def_named("NodeChange")?;
        walk_def_fields(index, record, &mut reader, |_, field, r| {
            match plan.head[field.position] {
                HeadPart::Guid => head.guid = Some(read_guid(index, field, r)?),
                HeadPart::Parent => {
                    walk_def_fields(index, target_of(index, field)?, r, |_, part, r| {
                        let kiwi = index.kiwi_field(part);
                        let is_text = matches!(kiwi.field_type, Some(KiwiFieldType::String));
                        match kiwi.name.as_str() {
                            "guid" if type_name(kiwi) == Some("GUID") && !kiwi.is_array => {
                                head.parent = Some(read_guid(index, part, r)?);
                            }
                            "position" if is_text && !kiwi.is_array => {
                                positions.truncate(first_byte);
                                let text = r.read_str()?;
                                push_str_budgeted(positions, text, budget, &mut position_res)?;
                            }
                            _ => skip_field(index, part, r, 1)?,
                        }
                        Ok(())
                    })?;
                }
                HeadPart::Type => head.node_type = Some(r.read_var_uint()?),
                HeadPart::Phase => head.phase = Some(r.read_var_uint()?),
                HeadPart::StyleType => head.style_type = Some(r.read_var_uint()?),
                HeadPart::InternalOnly => head.internal_only = r.read_bool()?,
                HeadPart::StateGroup => head.state_group = r.read_bool()?,
                HeadPart::PluginData => {
                    head.has_plugin_data = true;
                    skip_field(index, field, r, 0)?;
                }
                HeadPart::DashPattern => {
                    let before = r.remaining();
                    skip_field(index, field, r, 0)?;
                    // An empty array is a single length byte.
                    head.has_dashes = before - r.remaining() > 1;
                }
                HeadPart::CornerRadius => head.has_radius |= r.read_var_float()? > 0.0,
                HeadPart::CornerSmoothing => head.has_smoothing = r.read_var_float()? > 0.0,
                HeadPart::Content => {
                    let field_plan = plan.defs[plan.record][field.position];
                    walker.field(field, field_plan, Context::RECORD, 0, r)?;
                }
            }
            Ok(())
        })?;
        if !reader.is_eof() {
            return Err(codec(format!(
                "`NodeChange` record has {} trailing bytes",
                reader.remaining()
            )));
        }
        let binds = walker.binds;
        head.blurs_backdrop = walker.blurs_backdrop;
        let (fills, strokes) = (walker.fill_outlines, walker.stroke_outlines);
        // The type may follow the record's own outlines, so they are taken out again only here.
        if head.node_type.is_some() && plan.plain_shapes.contains(&head.node_type) {
            // The condition of `plain_shape_vector`, except that a radius counts even if its flag is off.
            let draws_stored_stroke = head.has_dashes || (head.has_smoothing && head.has_radius);
            let strokes = if draws_stored_stroke { 0..0 } else { strokes };
            let (first, last) = if fills.start <= strokes.start {
                (fills, strokes)
            } else {
                (strokes, fills)
            };
            self.blob_refs.drain(last);
            self.blob_refs.drain(first);
        }
        self.reservation.absorb(position_res);
        Ok((head, binds))
    }
}
