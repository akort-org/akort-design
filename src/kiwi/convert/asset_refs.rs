//! Variable and style references that name their target by asset key instead of by GUID.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, NodeId, WireGuid, WireNodeSlice};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::import_pass::ImportPurpose;
use super::node_import::NodeProjectionCtx;
use super::scene_headers::NodeDecoder;
use super::utf::guid_to_kiwi;

/// Map and `Vec` overhead charged for every indexed target.
const TARGET_OVERHEAD_BYTES: usize = 64;

/// The fields of nodes, override rows and text runs that name a shared style.
const STYLE_REFERENCE_FIELDS: [&str; 5] = [
    "styleIdForFill",
    "styleIdForStrokeFill",
    "styleIdForText",
    "styleIdForEffect",
    "styleIdForGrid",
];

const STYLE_ABSENT: &str = "LibraryStyleAbsent";
const STYLE_ABSENT_MESSAGE: &str = "a layer uses a version of a library style that is not in the file; the values stored on the layer are used instead";
const STYLE_NOT_LINKED: &str = "LibraryStyleNotLinked";
const STYLE_NOT_LINKED_MESSAGE: &str = "an editable import does not link library styles, whether or not the file contains them; the values stored on the layer are used instead";

/// A record that library references can name.
#[derive(Debug, Clone)]
pub(super) struct AssetTarget {
    key: String,
    version: String,
    record_order: u32,
    guid: WireGuid,
}

impl AssetTarget {
    /// `None` for a record without an asset key.
    pub(super) fn from_nc(nc: &KiwiValue, guid: WireGuid, record_order: u32) -> Option<Self> {
        let key = text_field(nc, "key");
        (!key.is_empty()).then(|| Self {
            key: key.to_owned(),
            version: text_field(nc, "version").to_owned(),
            record_order,
            guid,
        })
    }

    fn charged_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(TARGET_OVERHEAD_BYTES)
            .saturating_add(self.key.len().saturating_mul(2))
            .saturating_add(self.version.len())
    }
}

type TargetsByKey = BTreeMap<String, Vec<AssetTarget>>;

fn insert_target(targets: &mut TargetsByKey, target: AssetTarget) {
    targets.entry(target.key.clone()).or_default().push(target);
}

fn newest<'a>(targets: impl Iterator<Item = &'a AssetTarget>) -> Option<&'a AssetTarget> {
    targets.max_by_key(|target| target.record_order)
}

/// Resolves asset references to GUIDs in every record that is decoded whole.
#[derive(Debug, Default)]
pub(super) struct AssetIndex {
    /// Variables and their collections.
    variables: TargetsByKey,
    styles: TargetsByKey,
    /// Key and wanted version of every reference that only another version could satisfy.
    mismatches: RefCell<BTreeSet<(String, String)>>,
    diagnostics: RefCell<ImportDiagnostics>,
    _reservation: Option<MemoryReservation>,
}

impl AssetIndex {
    /// Stays empty for an editable import, which must keep library references as they are.
    pub(super) fn build<'a>(
        purpose: ImportPurpose,
        sets: impl Iterator<Item = &'a AssetTarget>,
        variables: &[(WireGuid, WireNodeSlice)],
        styles: &[(WireGuid, WireNodeSlice)],
        decoder: &NodeDecoder<'_>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let mut index = Self::default();
        if purpose == ImportPurpose::Editable {
            return Ok(index);
        }
        let mut reservation = budget.try_reserve(0)?;
        for set in sets {
            reserve_additional(budget, &mut reservation, set.charged_bytes())?;
            insert_target(&mut index.variables, set.clone());
        }
        for (records, targets) in [
            (variables, &mut index.variables),
            (styles, &mut index.styles),
        ] {
            for &(guid, slice) in records {
                let (nc, _nc_res) = decoder.whole(slice)?;
                if let Some(target) = AssetTarget::from_nc(&nc, guid, slice.record_order) {
                    reserve_additional(budget, &mut reservation, target.charged_bytes())?;
                    insert_target(targets, target);
                }
            }
        }
        index._reservation = Some(reservation);
        Ok(index)
    }

    /// Replaces asset references to variables, collections and styles that the file contains by GUIDs.
    pub(super) fn rewrite(&self, value: &mut KiwiValue) {
        if self.variables.is_empty() && self.styles.is_empty() {
            return;
        }
        match value {
            KiwiValue::Object(fields) => {
                for (name, child) in fields {
                    match name.as_str() {
                        "alias" | "variableSetID" => {
                            Self::rewrite_reference(child, |key, version| {
                                self.resolve_variable(key, version)
                            });
                        }
                        name if STYLE_REFERENCE_FIELDS.contains(&name) => {
                            Self::rewrite_reference(child, |key, version| {
                                self.resolve_style(key, version)
                            });
                        }
                        _ => {}
                    }
                    self.rewrite(child);
                }
            }
            KiwiValue::Array(items) => {
                for item in items {
                    self.rewrite(item);
                }
            }
            _ => {}
        }
    }

    fn rewrite_reference(
        reference: &mut KiwiValue,
        resolve: impl FnOnce(&str, &str) -> Option<WireGuid>,
    ) {
        let KiwiValue::Object(fields) = reference else {
            return;
        };
        if fields.contains_key("guid") {
            return;
        }
        let Some(guid) = fields.get("assetRef").and_then(|asset| {
            let (key, version) = (text_field(asset, "key"), text_field(asset, "version"));
            resolve(key, version)
        }) else {
            return;
        };
        fields.remove("assetRef");
        fields.insert("guid".to_owned(), guid_to_kiwi(guid));
    }

    /// The newest record of exactly `version`: the layer stores the values of an absent version itself.
    fn resolve_style(&self, key: &str, version: &str) -> Option<WireGuid> {
        let targets = self.styles.get(key)?.iter();
        newest(targets.filter(|t| t.version == version)).map(|t| t.guid)
    }

    /// The newest record of `version`, or else the newest one of any version.
    fn resolve_variable(&self, key: &str, version: &str) -> Option<WireGuid> {
        let targets = self.variables.get(key)?;
        if let Some(target) = newest(targets.iter().filter(|t| t.version == version)) {
            return Some(target.guid);
        }
        let newest = newest(targets.iter())?;
        let wanted = (key.to_owned(), version.to_owned());
        if self.mismatches.borrow_mut().insert(wanted) {
            self.diagnostics.borrow_mut().record(
                "LibraryAssetVersionMismatch",
                "a reference wants a version of a library variable or collection that is not in the file; the newest one there is used",
                Some(&newest.guid.to_string()),
            );
        }
        Some(newest.guid)
    }

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        self.diagnostics.into_inner()
    }
}

/// Called for each style slot of a node without a usable style GUID.
///
/// A render-only import resolves library references earlier, in `AssetIndex::rewrite`, so a reference
/// that still has only an `assetRef` names a style absent from the file.
pub(super) fn note_absent_library_style_ref(
    _slot: &str,
    reference: Option<&KiwiValue>,
    node: &NodeId,
    ctx: &NodeProjectionCtx<'_>,
) {
    let is_library =
        |style: &KiwiValue| style.field("guid").is_none() && style.field("assetRef").is_some();
    if !reference.is_some_and(is_library) {
        return;
    }
    match ctx.purpose {
        ImportPurpose::RenderOnly => record_absent_library_style(node.as_str(), ctx),
        ImportPurpose::Editable => ctx.diagnostics.borrow_mut().record(
            STYLE_NOT_LINKED,
            STYLE_NOT_LINKED_MESSAGE,
            Some(node.as_str()),
        ),
    }
}

/// Reports that `node` is drawn with the values stored beside a reference to an absent style.
pub(super) fn record_absent_library_style(node: &str, ctx: &NodeProjectionCtx<'_>) {
    let mut diagnostics = ctx.diagnostics.borrow_mut();
    diagnostics.record(STYLE_ABSENT, STYLE_ABSENT_MESSAGE, Some(node));
}

fn text_field<'a>(value: &'a KiwiValue, field: &str) -> &'a str {
    value
        .field(field)
        .and_then(KiwiValue::as_str)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::fixtures::KIWI_SCHEMA_BIN;
    use crate::ir::{AkDesignDocument, VariableDef, VariableValue};
    use crate::kiwi::convert::{FigImportSource, import_fig, import_fig_for_render};
    use crate::kiwi::render_scan::RenderScope;
    use crate::kiwi::{
        FIG_KIWI_DEFAULT_VERSION, FigContainerKind, encode_fig_container, encode_message,
        try_default_fig_schema,
    };
    use crate::limits::DesignLimits;

    use super::*;

    const SET: u32 = 1;
    const LIGHT: u32 = 11;
    const DARK: u32 = 12;

    fn obj<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(fields.map(|(name, v)| (name.to_owned(), v)).into())
    }

    fn text(value: &str) -> KiwiValue {
        KiwiValue::String(value.to_owned())
    }

    fn guid(session: u32, local: u32) -> KiwiValue {
        guid_to_kiwi(WireGuid::new(session, local))
    }

    fn by_guid(local: u32) -> KiwiValue {
        obj([("guid", guid(1, local))])
    }

    fn by_asset(key: &str, version: &str) -> KiwiValue {
        let asset = obj([("key", text(key)), ("version", text(version))]);
        obj([("assetRef", asset)])
    }

    fn with(mut record: KiwiValue, field: &str, value: KiwiValue) -> KiwiValue {
        let KiwiValue::Object(fields) = &mut record else {
            panic!("a record is an object");
        };
        fields.insert(field.to_owned(), value);
        record
    }

    fn published(record: KiwiValue, key: &str, version: &str) -> KiwiValue {
        with(with(record, "key", text(key)), "version", text(version))
    }

    fn record(id: KiwiValue, kind: &str, name: &str, parent: KiwiValue) -> KiwiValue {
        obj([
            ("guid", id),
            ("phase", KiwiValue::enum_named("CREATED")),
            ("type", KiwiValue::enum_named(kind)),
            ("name", text(name)),
            (
                "parentIndex",
                obj([("guid", parent), ("position", text("!"))]),
            ),
        ])
    }

    /// A collection with the modes `Light`, the default, and `Dark`.
    fn set(local: u32, name: &str) -> KiwiValue {
        let mode = |id, name, position| {
            obj([
                ("id", guid(1, id)),
                ("name", text(name)),
                ("sortPosition", text(position)),
            ])
        };
        let modes = vec![mode(DARK, "Dark", "b"), mode(LIGHT, "Light", "a")];
        with(
            record(guid(1, local), "VARIABLE_SET", name, guid(0, 2)),
            "variableSetModes",
            KiwiValue::Array(modes),
        )
    }

    fn data(kind: &str, field: &str, value: KiwiValue) -> KiwiValue {
        obj([
            ("dataType", KiwiValue::enum_named(kind)),
            ("resolvedDataType", KiwiValue::enum_named("FLOAT")),
            ("value", obj([(field, value)])),
        ])
    }

    fn float(value: f32) -> KiwiValue {
        data("FLOAT", "floatValue", KiwiValue::Float(value))
    }

    fn alias(target: KiwiValue) -> KiwiValue {
        data("ALIAS", "alias", target)
    }

    fn expression() -> KiwiValue {
        let sum = obj([("expressionFunction", KiwiValue::enum_named("ADDITION"))]);
        data("EXPRESSION", "expressionValue", sum)
    }

    fn variable(
        local: u32,
        name: &str,
        set: KiwiValue,
        values: Vec<(u32, KiwiValue)>,
    ) -> KiwiValue {
        let entries = values
            .into_iter()
            .map(|(mode, value)| obj([("modeID", guid(1, mode)), ("variableData", value)]))
            .collect();
        let record = record(guid(1, local), "VARIABLE", name, guid(0, 2));
        let record = with(record, "variableSetID", set);
        let record = with(
            record,
            "variableResolvedType",
            KiwiValue::enum_named("FLOAT"),
        );
        let entries = obj([("entries", KiwiValue::Array(entries))]);
        with(record, "variableDataValues", entries)
    }

    fn fig(resources: Vec<KiwiValue>) -> Vec<u8> {
        let mut root = record(guid(0, 0), "DOCUMENT", "Document", guid(0, 0));
        if let KiwiValue::Object(fields) = &mut root {
            fields.remove("parentIndex");
        }
        let internal = record(guid(0, 2), "CANVAS", "Internal", guid(0, 0));
        let mut records = vec![
            root,
            record(guid(0, 1), "CANVAS", "Page", guid(0, 0)),
            with(internal, "internalOnly", KiwiValue::Bool(true)),
        ];
        records.extend(resources);
        let message = obj([
            ("type", KiwiValue::enum_named("NODE_CHANGES")),
            ("sessionID", KiwiValue::Uint(0)),
            ("ackID", KiwiValue::Uint(0)),
            ("nodeChanges", KiwiValue::Array(records)),
        ]);
        let schema = try_default_fig_schema().expect("schema");
        let data = encode_message(schema, "Message", &message).expect("message");
        encode_fig_container(
            FigContainerKind::Design,
            FIG_KIWI_DEFAULT_VERSION,
            KIWI_SCHEMA_BIN,
            &data,
        )
        .expect("container")
    }

    fn render(bytes: &[u8]) -> AkDesignDocument {
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let source = FigImportSource::Bytes(bytes);
        let (doc, _) = import_fig_for_render(source, RenderScope::Document, &budget, &limits)
            .expect("render-only import");
        doc.clone()
    }

    fn edit(bytes: &[u8]) -> AkDesignDocument {
        import_fig(bytes).expect("editable import").0
    }

    fn codes(doc: &AkDesignDocument) -> Vec<(&str, u64)> {
        let preserved = doc.preserved.as_ref().expect("preserved");
        let entries = preserved.import_diagnostics().entries();
        entries
            .iter()
            .map(|(code, entry)| (code.as_str(), entry.count))
            .collect()
    }

    fn names<'a>(doc: &'a AkDesignDocument, collection: &str) -> Vec<&'a str> {
        let variables = &doc.collections[collection].variables;
        variables.keys().map(String::as_str).collect()
    }

    fn light<'a>(doc: &'a AkDesignDocument, name: &str) -> &'a VariableValue {
        let variable: &VariableDef = &doc.collections["Lib"].variables[name];
        &variable.values_by_mode["Light"]
    }

    fn alias_of(name: &str) -> VariableValue {
        VariableValue::Alias {
            collection: "Lib".to_owned(),
            name: name.to_owned(),
        }
    }

    fn library_fig() -> Vec<u8> {
        let library = || by_asset("set-key", "1:1");
        let link = alias(by_asset("base-key", "2:1"));
        fig(vec![
            published(set(SET, "Lib"), "set-key", "1:1"),
            variable(3, "link", library(), vec![(LIGHT, link)]),
            published(
                variable(2, "base", library(), vec![(LIGHT, float(4.0))]),
                "base-key",
                "2:1",
            ),
        ])
    }

    #[test]
    fn library_variable_lands_in_its_collection_with_its_alias() {
        let doc = render(&library_fig());
        assert_eq!(names(&doc, "Lib"), ["base", "link"]);
        assert_eq!(light(&doc, "base"), &VariableValue::Float(4.0));
        assert_eq!(light(&doc, "link"), &alias_of("base"));
        assert!(codes(&doc).is_empty(), "{:?}", codes(&doc));
    }

    #[test]
    fn editable_import_skips_library_variables_and_lists_no_guid_for_them() {
        let doc = edit(&library_fig());
        assert!(names(&doc, "Lib").is_empty());
        assert_eq!(codes(&doc), [("LibraryVariableSkipped", 2)]);
        let preserved = doc.preserved.clone().expect("preserved").into_inner();
        let mut listed = preserved.resource_guids.keys();
        assert!(!listed.any(|key| key.starts_with("variable:")));
    }

    #[test]
    fn missing_version_falls_back_to_the_newest_record_with_one_diagnostic() {
        let base = |local, name, version| {
            let values = vec![(LIGHT, float(1.0))];
            published(
                variable(local, name, by_guid(SET), values),
                "base-key",
                version,
            )
        };
        let link = |local, name, version| {
            let values = vec![(LIGHT, alias(by_asset("base-key", version)))];
            variable(local, name, by_guid(SET), values)
        };
        let doc = render(&fig(vec![
            set(SET, "Lib"),
            base(9, "old", "1:1"),
            base(2, "new", "1:2"),
            link(3, "exact", "1:1"),
            link(4, "gone", "7:7"),
            link(5, "gone too", "7:7"),
        ]));
        assert_eq!(light(&doc, "exact"), &alias_of("old"));
        assert_eq!(light(&doc, "gone"), &alias_of("new"));
        assert_eq!(light(&doc, "gone too"), &alias_of("new"));
        assert_eq!(codes(&doc), [("LibraryAssetVersionMismatch", 1)]);
    }

    fn target(key: &str, version: &str, record_order: u32, local: u32) -> AssetTarget {
        AssetTarget {
            key: key.to_owned(),
            version: version.to_owned(),
            record_order,
            guid: WireGuid::new(1, local),
        }
    }

    fn style(local: u32, name: &str, key: &str, version: &str) -> KiwiValue {
        let record = record(guid(1, local), "ROUNDED_RECTANGLE", name, guid(0, 2));
        let record = with(record, "styleType", KiwiValue::enum_named("FILL"));
        published(record, key, version)
    }

    fn layer(local: u32, field: &str, reference: KiwiValue) -> KiwiValue {
        let record = record(guid(1, local), "ROUNDED_RECTANGLE", "Layer", guid(0, 1));
        with(record, field, reference)
    }

    fn style_of<'a>(doc: &'a AkDesignDocument, node: &str, slot: &str) -> Option<&'a str> {
        let node = &doc.nodes[&NodeId::new(node.to_owned())];
        node.style_refs.get(slot).map(String::as_str)
    }

    fn samples<'a>(doc: &'a AkDesignDocument, code: &str) -> &'a [String] {
        let preserved = doc.preserved.as_ref().expect("preserved");
        &preserved.import_diagnostics().entries()[code].sample_node_ids
    }

    fn styled_fig() -> Vec<u8> {
        fig(vec![
            style(60, "old ink", "ink-key", "1:1"),
            style(61, "new ink", "ink-key", "1:2"),
            layer(50, "styleIdForFill", by_asset("ink-key", "1:1")),
            layer(51, "styleIdForStrokeFill", by_asset("ink-key", "1:2")),
            layer(52, "styleIdForFill", by_asset("ink-key", "7:7")),
            layer(53, "styleIdForFill", by_asset("gone-key", "1:1")),
            layer(54, "styleIdForFill", by_guid(60)),
        ])
    }

    #[test]
    fn library_styles_resolve_by_exact_version_and_absent_ones_are_reported() {
        let doc = render(&styled_fig());
        assert_eq!(style_of(&doc, "1:50", "fill"), Some("old ink"));
        assert_eq!(style_of(&doc, "1:51", "stroke"), Some("new ink"));
        assert_eq!(style_of(&doc, "1:52", "fill"), None);
        assert_eq!(style_of(&doc, "1:53", "fill"), None);
        assert_eq!(style_of(&doc, "1:54", "fill"), Some("old ink"));
        assert_eq!(codes(&doc), [(STYLE_ABSENT, 2)]);
        assert_eq!(samples(&doc, STYLE_ABSENT), ["1:52", "1:53"]);
    }

    #[test]
    fn editable_import_reports_library_styles_as_not_linked() {
        let doc = edit(&styled_fig());
        assert_eq!(style_of(&doc, "1:50", "fill"), None);
        assert_eq!(style_of(&doc, "1:54", "fill"), Some("old ink"));
        assert_eq!(codes(&doc), [(STYLE_NOT_LINKED, 4)]);
    }

    #[test]
    fn rewrite_resolves_every_style_field_also_in_override_rows() {
        let mut index = AssetIndex::default();
        insert_target(&mut index.styles, target("k", "1:1", 0, 2));
        insert_target(&mut index.styles, target("k", "1:1", 1, 3));
        insert_target(&mut index.styles, target("k", "1:2", 2, 4));
        for field in STYLE_REFERENCE_FIELDS {
            let node = |style: KiwiValue| {
                let rows = KiwiValue::Array(vec![obj([(field, style.clone())])]);
                let symbol = obj([("symbolOverrides", rows)]);
                obj([(field, style), ("symbolData", symbol)])
            };
            let mut value = node(by_asset("k", "1:1"));
            index.rewrite(&mut value);
            assert_eq!(value, node(by_guid(3)));

            let mut other_version = node(by_asset("k", "7:7"));
            index.rewrite(&mut other_version);
            assert_eq!(other_version, node(by_asset("k", "7:7")));
        }
        assert!(index.into_diagnostics().is_empty());
    }

    #[test]
    fn rewrite_leaves_other_kinds_known_guids_and_unknown_keys_alone() {
        let mut index = AssetIndex::default();
        insert_target(&mut index.variables, target("k", "1:1", 0, 2));
        insert_target(&mut index.styles, target("style", "1:1", 1, 3));
        let node = |set: KiwiValue| {
            let modes = vec![obj([("variableSetID", set)])];
            obj([
                ("styleIdForFill", by_asset("k", "1:1")),
                ("fillPaints", KiwiValue::Array(modes)),
                ("styleIdForText", by_asset("unknown", "1:1")),
                ("alias", by_asset("style", "1:1")),
                (
                    "variableSetID",
                    with(by_asset("k", "1:1"), "guid", guid(7, 7)),
                ),
            ])
        };
        let mut value = node(by_asset("k", "1:1"));
        index.rewrite(&mut value);
        assert_eq!(value, node(by_guid(2)));

        let mut untouched = node(by_asset("k", "1:1"));
        AssetIndex::default().rewrite(&mut untouched);
        assert_eq!(untouched, node(by_asset("k", "1:1")));
        assert!(index.into_diagnostics().is_empty());
    }

    #[test]
    fn only_the_default_mode_needs_a_value() {
        let bytes = fig(vec![
            set(SET, "Lib"),
            variable(2, "default only", by_guid(SET), vec![(LIGHT, float(1.0))]),
        ]);
        for doc in [render(&bytes), edit(&bytes)] {
            assert_eq!(names(&doc, "Lib"), ["default only"]);
            assert!(codes(&doc).is_empty(), "{:?}", codes(&doc));
        }
        let bytes = fig(vec![
            set(SET, "Lib"),
            variable(2, "dark only", by_guid(SET), vec![(DARK, float(1.0))]),
        ]);
        for doc in [render(&bytes), edit(&bytes)] {
            assert!(names(&doc, "Lib").is_empty());
            assert_eq!(codes(&doc), [("VariableValueMissing", 1)]);
        }
    }

    #[test]
    fn unusable_variables_take_their_aliases_with_them() {
        let to = |local| alias(by_guid(local));
        let member = |local, name, values| variable(local, name, by_guid(SET), values);
        let sum = vec![(LIGHT, float(1.0)), (DARK, expression())];
        let foreign = vec![(LIGHT, float(1.0)), (99, expression())];
        let doc = edit(&fig(vec![
            set(SET, "Lib"),
            member(2, "third", vec![(LIGHT, to(3))]),
            member(3, "second", vec![(LIGHT, float(1.0)), (DARK, to(4))]),
            member(4, "sum", sum),
            member(5, "loop a", vec![(LIGHT, to(6))]),
            member(6, "loop b", vec![(LIGHT, to(5))]),
            member(7, "foreign mode", foreign),
            variable(8, "orphan", by_guid(77), vec![(LIGHT, float(1.0))]),
        ]));
        assert_eq!(names(&doc, "Lib"), ["foreign mode", "loop a", "loop b"]);
        let expected = [
            ("VariableAliasMissing", 2),
            ("VariableSetMissing", 1),
            ("VariableValueUnsupported", 1),
        ];
        assert_eq!(codes(&doc), expected);
    }

    #[test]
    fn a_set_without_modes_keeps_variables_with_any_usable_value() {
        let bare = with(
            set(SET, "Lib"),
            "variableSetModes",
            KiwiValue::Array(vec![]),
        );
        let member = |local, name, values| variable(local, name, by_guid(SET), values);
        let doc = edit(&fig(vec![
            bare,
            member(
                2,
                "partly",
                vec![(LIGHT, float(1.0)), (DARK, alias(by_guid(77)))],
            ),
            member(3, "lost", vec![(LIGHT, alias(by_guid(77)))]),
            member(4, "empty", vec![]),
        ]));
        assert_eq!(names(&doc, "Lib"), ["partly"]);
        let expected = [("VariableAliasMissing", 1), ("VariableValueMissing", 1)];
        assert_eq!(codes(&doc), expected);
    }

    #[test]
    fn collections_and_variables_that_share_a_name_all_stay() {
        let twin = |local: u32, set: u32| {
            let values = vec![(LIGHT, float(local as f32))];
            variable(local, "size", by_guid(set), values)
        };
        let doc = edit(&fig(vec![
            set(SET, "Lib"),
            set(20, "Lib"),
            twin(2, SET),
            twin(3, SET),
            twin(4, 20),
        ]));
        assert_eq!(doc.collections.len(), 2);
        assert_eq!(names(&doc, "Lib").len(), 2);
        assert_eq!(light(&doc, "size"), &VariableValue::Float(2.0));
        for (key, collection) in &doc.collections {
            assert_eq!(key, &collection.name);
            for (name, variable) in &collection.variables {
                assert_eq!(name, &variable.name);
            }
        }
        assert!(codes(&doc).is_empty(), "{:?}", codes(&doc));
    }
}
