use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::FileDigest;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, CodeConnectEntry, CodeConnectLabel, ColorRgba,
    CompactWireStore, DocumentColorProfile, EditPlan, ModuleKind, NodeId, NodeKind, NodeRecord,
    PageMeta, Paint, PaintKind, ParsedModule, PreservedFigData, ProjectManifest, PropertyValue,
    RawBlobRef, RawWireField, SharedStyle, SharedStyleKind, SizingMode, SourceId, SplitProject,
    TextData, Transform2D, UseDecl, VariableBindings, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::kiwi::{
    KiwiSchema, KiwiValue, WireMessageSplicer, WireStoreReader, decode_binary_schema,
    decode_field_exact_with_limits, encode_field_with_budget, kiwi_to_property,
    property_to_kiwi_for_field, try_default_fig_schema,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::traits::DesignFormatter;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

pub struct MockFormatter {
    pad_bytes: usize,
}

impl MockFormatter {
    pub fn new() -> Self {
        Self { pad_bytes: 0 }
    }

    pub fn oversized(pad_bytes: usize) -> Self {
        Self { pad_bytes }
    }
}

impl DesignFormatter for MockFormatter {
    fn format(&self, doc: &AkDesignDocument) -> String {
        let mut out = serde_json::to_string_pretty(doc).expect("serialize doc");
        if self.pad_bytes > 0 {
            out.push_str(&" ".repeat(self.pad_bytes));
        }
        out
    }

    fn format_module(&self, module: &ParsedModule) -> DesignResult<String> {
        let mut out = serde_json::to_string_pretty(module)
            .map_err(|err| DesignError::Codec(err.to_string()))?;
        if self.pad_bytes > 0 {
            out.push_str(&" ".repeat(self.pad_bytes));
        }
        Ok(out)
    }

    fn assign_missing_ids(&self, _doc: &mut AkDesignDocument) {}
}

pub fn make_digest(seed: u8, mtime_nanos: i128) -> FileDigest {
    FileDigest {
        len: 128 + u64::from(seed),
        mtime_nanos,
        sha256: format!("{seed:02x}").repeat(32),
    }
}

pub fn make_node(id: &str, source_id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new(source_id).expect("valid source_id")),
        kind,
        name: name.to_owned(),
        ..NodeRecord::default()
    }
}

pub fn build_rich_document() -> (AkDesignDocument, AssetStore) {
    let mut doc = AkDesignDocument {
        name: "Acme Design".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut color_vars = BTreeMap::new();
    color_vars.insert(
        "brand.primary".to_owned(),
        VariableDef {
            name: "brand.primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Color(ColorRgba::new(0.1, 0.4, 0.9, 1.0)),
            )]),
            description: Some("Primary brand blue".to_owned()),
            semantic: None,
            usage: None,
        },
    );
    doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "light".to_owned(),
            }],
            variables: color_vars,
        },
    );
    doc.styles.insert(
        "surface.card".to_owned(),
        SharedStyle {
            name: "surface.card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let mut comp_btn = make_node("comp.btn", "comp.btn", NodeKind::Component, "PrimaryButton");
    comp_btn.wire_guid = Some(WireGuid::new(1, 10));
    comp_btn.order_key = "a0".to_owned();
    comp_btn.children = vec![NodeId::new("comp.btn.label")];
    comp_btn.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.1, 0.4, 0.9, 1.0),
            token_ref: Some("colors.brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut comp_btn_label = make_node("comp.btn.label", "comp.btn.label", NodeKind::Text, "Label");
    comp_btn_label.parent = Some(NodeId::new("comp.btn"));
    comp_btn_label.wire_guid = Some(WireGuid::new(1, 11));
    comp_btn_label.order_key = "a0".to_owned();
    comp_btn_label.text = Some(TextData {
        content: "Click".to_owned(),
        ..TextData::default()
    });

    let mut comp_card = make_node("comp.card", "comp.card", NodeKind::Component, "CardShell");
    comp_card.wire_guid = Some(WireGuid::new(1, 20));
    comp_card.order_key = "a1".to_owned();
    comp_card.children = vec![NodeId::new("comp.card.cta")];

    let mut comp_card_cta = make_node("comp.card.cta", "comp.card.cta", NodeKind::Instance, "CTA");
    comp_card_cta.parent = Some(NodeId::new("comp.card"));
    comp_card_cta.wire_guid = Some(WireGuid::new(1, 21));
    comp_card_cta.order_key = "a0".to_owned();
    comp_card_cta.component_id = Some(NodeId::new("comp.btn"));

    let mut section_1 = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    section_1.wire_guid = Some(WireGuid::new(2, 1));
    section_1.order_key = "a0".to_owned();
    section_1.children = vec![NodeId::new("sec.flows.badge")];

    let mut section_badge = make_node(
        "sec.flows.badge",
        "sec.flows.badge",
        NodeKind::Rectangle,
        "Badge",
    );
    section_badge.parent = Some(NodeId::new("sec.flows"));
    section_badge.wire_guid = Some(WireGuid::new(2, 2));
    section_badge.order_key = "a0".to_owned();

    let mut artboard_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    artboard_home.is_artboard = true;
    artboard_home.wire_guid = Some(WireGuid::new(3, 1));
    artboard_home.order_key = "a1".to_owned();
    artboard_home.width = 1440.0;
    artboard_home.height = 900.0;
    artboard_home.children = vec![NodeId::new("screen.home.hero")];

    let mut hero_card = make_node(
        "screen.home.hero",
        "screen.home.hero",
        NodeKind::Frame,
        "HeroCard",
    );
    hero_card.parent = Some(NodeId::new("screen.home"));
    hero_card.wire_guid = Some(WireGuid::new(3, 2));
    hero_card.order_key = "a0".to_owned();
    hero_card.transform = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 40.0,
        m10: 0.0,
        m11: 1.0,
        m12: 80.0,
    };
    hero_card.width = 640.0;
    hero_card.height = 240.0;
    hero_card.layout_sizing_h = SizingMode::Fill;
    hero_card.layout_sizing_v = SizingMode::Hug;
    hero_card.children = vec![
        NodeId::new("screen.home.hero.title"),
        NodeId::new("screen.home.hero.btn"),
    ];

    let mut hero_title = make_node(
        "screen.home.hero.title",
        "screen.home.hero.title",
        NodeKind::Text,
        "Title",
    );
    hero_title.parent = Some(NodeId::new("screen.home.hero"));
    hero_title.wire_guid = Some(WireGuid::new(3, 3));
    hero_title.order_key = "a0".to_owned();
    hero_title.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("fills[0]".to_owned(), "colors.brand.primary".to_owned())]),
    };
    hero_title.text = Some(TextData {
        content: "Welcome".to_owned(),
        ..TextData::default()
    });

    let mut hero_btn = make_node(
        "screen.home.hero.btn",
        "screen.home.hero.btn",
        NodeKind::Instance,
        "HeroButton",
    );
    hero_btn.parent = Some(NodeId::new("screen.home.hero"));
    hero_btn.wire_guid = Some(WireGuid::new(3, 4));
    hero_btn.order_key = "a1".to_owned();
    hero_btn.component_id = Some(NodeId::new("comp.btn"));

    let mut offboard_note = make_node(
        "note.scratch",
        "note.scratch",
        NodeKind::Text,
        "ScratchNote",
    );
    offboard_note.wire_guid = Some(WireGuid::new(4, 1));
    offboard_note.order_key = "a2".to_owned();
    offboard_note.text = Some(TextData {
        content: "Off-artboard note".to_owned(),
        ..TextData::default()
    });

    let mut artboard_settings = make_node(
        "screen.settings",
        "screen.settings",
        NodeKind::Frame,
        "Settings",
    );
    artboard_settings.is_artboard = true;
    artboard_settings.wire_guid = Some(WireGuid::new(5, 1));
    artboard_settings.order_key = "a3".to_owned();
    artboard_settings.width = 1440.0;
    artboard_settings.height = 900.0;

    for node in [
        comp_btn,
        comp_btn_label,
        comp_card,
        comp_card_cta,
        section_1,
        section_badge,
        artboard_home,
        hero_card,
        hero_title,
        hero_btn,
        offboard_note,
        artboard_settings,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    doc.pages = vec![
        PageMeta {
            id: NodeId::new("page.app"),
            name: "App".to_owned(),
            background: Some(ColorRgba::new(0.95, 0.95, 0.97, 1.0)),
            background_token: None,
            root_children: vec![
                NodeId::new("sec.flows"),
                NodeId::new("screen.home"),
                NodeId::new("note.scratch"),
                NodeId::new("screen.settings"),
            ],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("comp.btn"), NodeId::new("comp.card")],
        },
    ];

    doc.code_connect.insert(
        "screen.home".to_owned(),
        CodeConnectEntry {
            node_id: "screen.home".to_owned(),
            source: "src/screens/Home.tsx".to_owned(),
            component_name: "HomeScreen".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let mut preserved = PreservedFigData {
        container_version: 21,
        color_profile: DocumentColorProfile::Srgb,
        ..PreservedFigData::default()
    };
    preserved.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "ab".repeat(32),
            bytes_b64: "AAAA".to_owned(),
        },
    );
    preserved
        .source_to_wire
        .insert(NodeId::new("screen.home"), WireGuid::new(3, 1));
    preserved.node_unmodeled_fields.insert(
        WireGuid::new(3, 1),
        BTreeMap::from([(
            "customFlag".to_owned(),
            RawWireField {
                kiwi_bytes: vec![1],
            },
        )]),
    );
    doc.preserved = Some(preserved.into());

    let mut assets = AssetStore::new();
    let img_hash = "cd".repeat(32);
    assets.insert(
        img_hash.clone(),
        vec![0x89, 0x50, 0x4E, 0x47],
        AssetSnapshot {
            sha256: img_hash,
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: 4,
        },
    );

    (doc, assets)
}

pub fn plan_to_split_project(
    plan: &EditPlan,
    assets: AssetStore,
) -> (SplitProject, BTreeMap<String, FileDigest>) {
    let mut manifest = ProjectManifest::default();
    let mut modules = BTreeMap::new();
    let mut preservation = None;
    let mut digests = BTreeMap::new();

    for (idx, write) in plan.writes.iter().enumerate() {
        digests.insert(
            write.rel_path.clone(),
            make_digest(
                (idx as u8) + 1,
                1_700_000_000_000_000_000 + (idx as i128) * 1_000,
            ),
        );
        if write.rel_path == "akdesign.toml" {
            let text = std::str::from_utf8(&write.contents).expect("utf8 manifest");
            manifest = toml::from_str(text).expect("parse manifest");
        } else if write.rel_path == "preservation/fig-envelope.json" {
            let parsed: PreservedFigData =
                serde_json::from_slice(&write.contents).expect("parse preserved");
            preservation = Some(parsed.into());
        } else if write.rel_path.ends_with(".akd") {
            let module: ParsedModule =
                serde_json::from_slice(&write.contents).expect("parse module");
            modules.insert(write.rel_path.clone(), module);
        }
    }

    (
        SplitProject {
            manifest,
            modules,
            preservation,
            assets,
        },
        digests,
    )
}

pub fn minimal_f37_project_with_owner(
    owner_path: &str,
    owner_kind: ModuleKind,
    owner_uses: Vec<UseDecl>,
    owner_nodes: BTreeMap<NodeId, NodeRecord>,
    extra_modules: BTreeMap<String, ParsedModule>,
) -> (SplitProject, BTreeMap<String, FileDigest>) {
    let mut modules = extra_modules;
    modules.insert(
        owner_path.to_owned(),
        ParsedModule {
            kind: owner_kind,
            rel_path: owner_path.to_owned(),
            uses: owner_uses,
            slots: BTreeMap::new(),
            slot_fills: BTreeMap::new(),
            document: AkDesignDocument {
                name: "F37 Test".to_owned(),
                version: 1,
                color_profile: DocumentColorProfile::Srgb,
                nodes: owner_nodes,
                ..Default::default()
            },
            spans: BTreeMap::new(),
            preservation_ref: None,
            made_ids: Vec::new(),
        },
    );
    let mut digests = BTreeMap::new();
    for (idx, path) in modules.keys().enumerate() {
        digests.insert(
            path.clone(),
            make_digest((idx as u8) + 1, 1_700_000_000_000_000_000 + idx as i128),
        );
    }
    (
        SplitProject {
            manifest: ProjectManifest {
                name: "F37 Test".to_owned(),
                ..Default::default()
            },
            modules,
            preservation: None,
            assets: AssetStore::new(),
        },
        digests,
    )
}

pub fn build_wire_store_for_guids(guids: &[WireGuid]) -> CompactWireStore {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    let mut splicer = WireMessageSplicer::new(&budget).expect("wire splicer");
    for &guid in guids {
        let nc = KiwiValue::Object(BTreeMap::from([
            (
                "guid".to_owned(),
                KiwiValue::Object(BTreeMap::from([
                    ("sessionID".to_owned(), KiwiValue::Uint(guid.session_id)),
                    ("localID".to_owned(), KiwiValue::Uint(guid.local_id)),
                ])),
            ),
            ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
            ("type".to_owned(), KiwiValue::enum_named("FRAME")),
        ]));
        splicer
            .push_node_change_value(schema, &nc)
            .expect("push node change");
    }
    let (store, _res) = splicer
        .finish_compact_store(schema, &limits)
        .expect("finish compact wire store");
    store
}

pub fn encode_node_change_field(
    schema: &KiwiSchema,
    field_name: &str,
    value: &PropertyValue,
) -> RawWireField {
    let field = schema
        .field_of("NodeChange", field_name)
        .expect("NodeChange field");
    let kv = property_to_kiwi_for_field(schema, field, value).expect("property to kiwi");
    let budget = RequestMemoryBudget::default();
    let (kiwi_bytes, _res) =
        encode_field_with_budget(schema, field, &kv, &budget).expect("encode field");
    RawWireField { kiwi_bytes }
}

pub fn read_preserved_nc_field(
    preserved: &PreservedFigData,
    wg: WireGuid,
    field_name: &str,
) -> Option<PropertyValue> {
    let decoded_schema = (!preserved.schema_blob.is_empty())
        .then(|| decode_binary_schema(&preserved.schema_blob).ok())
        .flatten();
    let schema = match decoded_schema.as_ref() {
        Some(s) => s,
        None => try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
    };
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    if let Some(raw_field) = preserved
        .node_unmodeled_fields
        .get(&wg)
        .and_then(|m| m.get(field_name))
    {
        let field = schema.field_of("NodeChange", field_name)?;
        let (kv, _res) =
            decode_field_exact_with_limits(schema, field, &raw_field.kiwi_bytes, &budget, &limits)
                .ok()?;
        return Some(kiwi_to_property(&kv));
    }
    let reader = WireStoreReader::open(schema, &preserved.wire_store, &budget, &limits).ok()?;
    let (nc, _res) = reader
        .decode_primary_node_change(schema, &preserved.wire_store, wg, &budget, &limits)
        .ok()??;
    nc.field(field_name).map(kiwi_to_property)
}

pub fn read_preserved_blob_payload(preserved: &PreservedFigData, idx: u32) -> Option<Vec<u8>> {
    let decoded_schema = (!preserved.schema_blob.is_empty())
        .then(|| decode_binary_schema(&preserved.schema_blob).ok())
        .flatten();
    let schema = match decoded_schema.as_ref() {
        Some(s) => s,
        None => try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
    };
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    if preserved.wire_store.has_blob(idx) {
        let reader = WireStoreReader::open(schema, &preserved.wire_store, &budget, &limits).ok()?;
        return reader
            .blob_payload(&preserved.wire_store, idx)
            .ok()?
            .map(|b| b.to_vec());
    }
    preserved
        .extra_blobs
        .get(&idx)
        .and_then(|raw| BASE64_STANDARD.decode(&raw.bytes_b64).ok())
}

pub fn preserved_to_fa253fa_json(
    sc: &PreservedFigData,
    fallback_blob0: &[u8],
    glass_wg: WireGuid,
    export_settings_json: &serde_json::Value,
    extra_glass_fields: &[(&str, serde_json::Value)],
) -> Vec<u8> {
    let decoded_schema = (!sc.schema_blob.is_empty())
        .then(|| decode_binary_schema(&sc.schema_blob).ok())
        .flatten();
    let schema = match decoded_schema.as_ref() {
        Some(s) => s,
        None => try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
    };
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    let reader =
        WireStoreReader::open(schema, &sc.wire_store, &budget, &limits).expect("wire reader");

    let mut raw_nc_map = serde_json::Map::new();
    for (&wg, slices) in &sc.wire_store.node_slices {
        let mut decoded = Vec::with_capacity(slices.len());
        for &slice in slices {
            let (kv, _res) = reader
                .decode_node_slice(schema, slice, &budget, &limits)
                .expect("decode slice");
            let mut val = serde_json::to_value(kiwi_to_property(&kv)).expect("prop to json");
            if wg == glass_wg
                && let Some(obj) = val.as_object_mut()
            {
                obj.remove("exportSettings");
                for (k, v) in extra_glass_fields {
                    obj.insert((*k).to_owned(), v.clone());
                }
            }
            decoded.push(val);
        }
        let entry = if decoded.len() == 1 {
            decoded.pop().expect("single slice")
        } else {
            serde_json::Value::Array(decoded)
        };
        raw_nc_map.insert(format!("{}:{}", wg.session_id, wg.local_id), entry);
    }

    let mut blobs_map = serde_json::Map::new();
    if sc.wire_store.blob_count() > 0 {
        for idx in 0..sc.wire_store.blob_count() as u32 {
            let bytes = reader
                .blob_payload(&sc.wire_store, idx)
                .expect("blob payload")
                .expect("blob present");
            let blob_ref = RawBlobRef {
                index: idx,
                sha256: hex::encode(Sha256::digest(bytes)),
                bytes_b64: BASE64_STANDARD.encode(bytes),
            };
            blobs_map.insert(
                idx.to_string(),
                serde_json::to_value(&blob_ref).expect("blob json"),
            );
        }
    } else {
        let blob_ref = RawBlobRef {
            index: 0,
            sha256: hex::encode(Sha256::digest(fallback_blob0)),
            bytes_b64: BASE64_STANDARD.encode(fallback_blob0),
        };
        blobs_map.insert(
            "0".to_owned(),
            serde_json::to_value(&blob_ref).expect("blob0 json"),
        );
    }

    let mut root = serde_json::to_value(sc).expect("sc to json");
    let obj = root.as_object_mut().expect("sidecar root object");
    obj.remove("wire_store");
    obj.remove("extra_blobs");
    obj.insert(
        "raw_node_changes".to_owned(),
        serde_json::Value::Object(raw_nc_map),
    );
    obj.insert("blobs".to_owned(), serde_json::Value::Object(blobs_map));
    obj.insert(
        "node_unmodeled_fields".to_owned(),
        serde_json::json!({
            format!("{}:{}", glass_wg.session_id, glass_wg.local_id): {
                "exportSettings": export_settings_json,
            }
        }),
    );
    serde_json::to_vec_pretty(&root).expect("serialize legacy fa253fa sidecar")
}
