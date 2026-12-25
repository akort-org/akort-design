use std::collections::BTreeMap;

use akort_design::error::{DesignError, ErrorCode};
use akort_design::ir::mcp::{McpRequest as TypedMcpRequest, McpResponse as TypedMcpResponse};
use akort_design::ir::{
    AssetSnapshot, AssetStore, CapabilityDiagnostic, ConditionalIf, ConditionalSchema,
    ConditionalThen, EmptyObject, GroupedToolSchema, InputSchema, JsonRpcId, LimitsProfile,
    McpCodeConnectEntry, McpContentBlock, McpMetadataContent, McpRequestParams,
    McpRequestParseError, McpResponseResult, McpScreenshotContent, McpStructuredContent,
    McpToolResult, McpToolsListPayload, ProjectLimitsConfig, ProjectManifest, PropertySchema,
    PropertyValue, RgbaImage, ToolSchema, VerifyDesignParams,
};
use akort_design::limits::{self, DesignLimits, RequestMemoryBudget};

#[test]
fn limits_frozen_values() {
    let d = DesignLimits::default();
    assert_eq!(limits::MAX_FIG_INPUT_BYTES, 16 * 1024 * 1024);
    assert_eq!(d.max_fig_input_bytes, limits::MAX_FIG_INPUT_BYTES);
    assert_eq!(limits::MAX_ZIP_UNCOMPRESSED_BYTES, 64 * 1024 * 1024);
    assert_eq!(
        d.max_zip_uncompressed_bytes,
        limits::MAX_ZIP_UNCOMPRESSED_BYTES
    );
    assert_eq!(limits::MAX_ZIP_ENTRIES, 1024);
    assert_eq!(d.max_zip_entries, limits::MAX_ZIP_ENTRIES);
    assert_eq!(limits::MAX_KIWI_DECOMPRESSED_BYTES, 64 * 1024 * 1024);
    assert_eq!(
        d.max_kiwi_decompressed_bytes,
        limits::MAX_KIWI_DECOMPRESSED_BYTES
    );
    assert_eq!(limits::MAX_ZSTD_WINDOW_BYTES, 8 * 1024 * 1024);
    assert_eq!(d.max_zstd_window_bytes, limits::MAX_ZSTD_WINDOW_BYTES);
    assert_eq!(limits::MAX_SCHEMA_DEFS, 2048);
    assert_eq!(d.max_schema_defs, limits::MAX_SCHEMA_DEFS);
    assert_eq!(limits::MAX_NODE_CHANGES, 50_000);
    assert_eq!(d.max_node_changes, limits::MAX_NODE_CHANGES);
    assert_eq!(limits::MAX_SOURCE_BYTES, 4 * 1024 * 1024);
    assert_eq!(d.max_source_bytes, limits::MAX_SOURCE_BYTES);
    assert_eq!(limits::MAX_AST_DEPTH, 128);
    assert_eq!(d.max_ast_depth, limits::MAX_AST_DEPTH);
    assert_eq!(limits::MAX_NODES, 5000);
    assert_eq!(d.max_nodes, limits::MAX_NODES);
    assert_eq!(limits::MAX_ARTBOARDS, 64);
    assert_eq!(d.max_artboards, limits::MAX_ARTBOARDS);
    assert_eq!(limits::MAX_PROJECT_FILES, 256);
    assert_eq!(d.max_project_files, limits::MAX_PROJECT_FILES);
    assert_eq!(limits::MAX_PROJECT_TOTAL_BYTES, 32 * 1024 * 1024);
    assert_eq!(d.max_project_total_bytes, limits::MAX_PROJECT_TOTAL_BYTES);
    assert_eq!(limits::MAX_IMAGE_EDGE, 16_384);
    assert_eq!(d.max_image_edge, limits::MAX_IMAGE_EDGE);
    assert_eq!(limits::MAX_IMAGE_ENCODED_BYTES, 16 * 1024 * 1024);
    assert_eq!(limits::MAX_IMAGE_DECODED_BYTES, 128 * 1024 * 1024);
    assert_eq!(d.max_image_decoded_bytes, limits::MAX_IMAGE_DECODED_BYTES);
    assert_eq!(limits::MAX_POLYGON_SIDES, 1024);

    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let r1 = budget
        .try_reserve(24 * 1024 * 1024)
        .expect("reserve 24 MiB");
    assert_eq!(budget.current_bytes(), 24 * 1024 * 1024);
    assert!(
        budget.try_reserve(48 * 1024 * 1024).is_err(),
        "24 MiB + 48 MiB must exceed 64 MiB shared budget"
    );
    drop(r1);
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(budget.peak_bytes(), 24 * 1024 * 1024);
    assert_eq!(limits::MAX_EXPANDED_INSTANCES, 10_000);
    assert_eq!(d.max_expanded_instances, limits::MAX_EXPANDED_INSTANCES);
    assert_eq!(limits::MAX_INSTANCE_DEPTH, 32);
    assert_eq!(d.max_instance_depth, limits::MAX_INSTANCE_DEPTH);
    assert_eq!(limits::MAX_RENDER_EDGE, 16_384);
    assert_eq!(d.max_render_edge, limits::MAX_RENDER_EDGE);
    assert_eq!(limits::MAX_RENDER_PIXELS, 67_108_864);
    assert_eq!(limits::MAX_CPU_RENDER_PIXELS, 33_554_432);
    assert_eq!(d.max_render_pixels, limits::MAX_RENDER_PIXELS);
    assert_eq!(limits::MAX_PEAK_REQUEST_BYTES, 512 * 1024 * 1024);
    assert_eq!(d.max_peak_request_bytes, limits::MAX_PEAK_REQUEST_BYTES);
    assert_eq!(limits::MAX_OVERLAP_CHECKS, 100_000);
    assert_eq!(d.max_overlap_checks, limits::MAX_OVERLAP_CHECKS);
    assert_eq!(limits::MAX_OVERLAP_REPORTS, 500);
    assert_eq!(d.max_overlap_reports, limits::MAX_OVERLAP_REPORTS);
    assert_eq!(limits::DEFAULT_MAX_MATRIX, 16);
    assert_eq!(d.default_max_matrix, limits::DEFAULT_MAX_MATRIX);
    assert_eq!(limits::MAX_MCP_REQUEST_BYTES, 256 * 1024);
    assert_eq!(d.max_mcp_request_bytes, limits::MAX_MCP_REQUEST_BYTES);
    assert_eq!(limits::MAX_MCP_RESPONSE_BYTES, 4 * 1024 * 1024);
    assert_eq!(d.max_mcp_response_bytes, limits::MAX_MCP_RESPONSE_BYTES);
    assert_eq!(limits::MAX_INSPECTOR_JSON_BYTES, 1024 * 1024);
    assert_eq!(d.max_inspector_json_bytes, limits::MAX_INSPECTOR_JSON_BYTES);
    assert_eq!(limits::MAX_INSPECTOR_DEPTH, 16);
    assert_eq!(d.max_inspector_depth, limits::MAX_INSPECTOR_DEPTH);
}

#[test]
fn raised_image_render_and_peak_caps_agree_across_profiles() {
    for l in [
        DesignLimits::default(),
        DesignLimits::large_file(),
        DesignLimits::hard_max(),
    ] {
        assert_eq!(l.max_image_edge, 16_384);
        assert_eq!(l.max_image_decoded_bytes, 128 * 1024 * 1024);
        assert_eq!(l.max_render_edge, 16_384);
        assert_eq!(l.max_render_pixels, 67_108_864);
        assert_eq!(l.max_peak_request_bytes, 512 * 1024 * 1024);
    }
}

#[test]
fn design_limits_large_file_hard_max_and_manifest_precedence() {
    let lf = DesignLimits::large_file();
    let hm = DesignLimits::hard_max();
    assert_eq!(lf.max_nodes, 100_000);
    assert_eq!(lf.max_node_changes, 100_000);
    assert_eq!(lf.max_project_total_bytes, hm.max_project_total_bytes);
    assert_eq!(lf.max_artboards, 512);
    assert_eq!(lf.max_expanded_instances, 100_000);
    assert_eq!(lf.max_peak_request_bytes, limits::MAX_PEAK_REQUEST_BYTES);
    assert_eq!(
        hm.max_peak_request_bytes,
        limits::HARD_MAX_PEAK_REQUEST_BYTES
    );
    assert_eq!(hm.max_project_total_bytes, 256 * 1024 * 1024);

    let mut bogus = DesignLimits::hard_max();
    bogus.max_nodes = 0;
    bogus.max_peak_request_bytes = usize::MAX;
    bogus.max_image_edge = u32::MAX;
    bogus.max_render_pixels = u64::MAX;
    let clamped = bogus.clamped_to_hard_ceilings();
    assert_eq!(clamped.max_nodes, 1);
    assert_eq!(
        clamped.max_peak_request_bytes,
        limits::HARD_MAX_PEAK_REQUEST_BYTES
    );
    assert_eq!(clamped.max_image_edge, limits::HARD_MAX_IMAGE_EDGE);
    assert_eq!(clamped.max_render_pixels, limits::HARD_MAX_RENDER_PIXELS);

    // Explicit lower caller cap C < D is NEVER raised by manifest large_file().
    let strict_caller = DesignLimits {
        max_nodes: 1_000,
        max_artboards: 8,
        max_peak_request_bytes: 16 * 1024 * 1024,
        ..DesignLimits::default()
    };
    let resolved = DesignLimits::resolve_with_manifest(&strict_caller, true, Some(&lf));
    assert_eq!(resolved.max_nodes, 1_000);
    assert_eq!(resolved.max_artboards, 8);
    assert_eq!(resolved.max_peak_request_bytes, 16 * 1024 * 1024);
    // Unchanged default fields (C == D) adopt manifest large_file().
    assert_eq!(resolved.max_project_files, lf.max_project_files);
    assert_eq!(resolved.max_expanded_instances, lf.max_expanded_instances);

    // allow_manifest_limits == false NEVER raises default caller limits.
    let disallowed =
        DesignLimits::resolve_with_manifest(&DesignLimits::default(), false, Some(&lf));
    assert_eq!(disallowed.max_nodes, limits::MAX_NODES);
    assert_eq!(disallowed.max_artboards, limits::MAX_ARTBOARDS);

    // Lower manifest cap still tightens even when allow_manifest_limits == false.
    let tighter_manifest = DesignLimits {
        max_peak_request_bytes: 8 * 1024 * 1024,
        ..DesignLimits::default()
    };
    let tightened = DesignLimits::resolve_with_manifest(
        &DesignLimits::default(),
        false,
        Some(&tighter_manifest),
    );
    assert_eq!(tightened.max_peak_request_bytes, 8 * 1024 * 1024);

    // Explicit higher caller override C > D takes C.max(M) clamped to HARD_MAX_*.
    let higher = DesignLimits::resolve_with_manifest(&lf, true, Some(&DesignLimits::default()));
    assert_eq!(higher.max_nodes, lf.max_nodes);
    assert_eq!(higher.max_artboards, lf.max_artboards);

    // ProjectLimitsConfig TOML parsing, clamping & zero rejection.
    let manifest: ProjectManifest =
        toml::from_str("name = \"Big\"\n[limits]\nprofile = \"large_file\"\nmax_nodes = 999999\n")
            .expect("parse manifest with [limits]");
    let cfg = manifest.limits.expect("[limits] parsed");
    assert_eq!(cfg.profile, Some(LimitsProfile::LargeFile));
    assert_eq!(
        cfg.to_validated_limits().expect("clamped").max_nodes,
        limits::HARD_MAX_NODES
    );
    let zero_cfg = ProjectLimitsConfig {
        max_nodes: Some(0),
        ..Default::default()
    };
    assert!(zero_cfg.to_validated_limits().is_err());
}

#[test]
fn request_memory_budget_with_effective_cap_shares_accounting_and_enforces_min() {
    let parent = RequestMemoryBudget::new(10_000);
    let scoped = parent.with_effective_cap(4_000);
    // Cannot raise cap above parent.
    assert_eq!(scoped.with_effective_cap(99_000).limit_bytes(), 4_000);
    assert_eq!(parent.with_effective_cap(99_000).limit_bytes(), 10_000);
    assert_eq!(scoped.limit_bytes(), 4_000);

    let r_parent = parent.try_reserve(2_500).expect("parent reserve 2500");
    assert_eq!(scoped.current_bytes(), 2_500);
    assert_eq!(scoped.remaining_bytes(), 1_500);
    assert_eq!(parent.remaining_bytes(), 7_500);

    // Scoped rejects exceeding min(parent, cap) = 4000 while parent would allow it.
    let err = scoped
        .try_reserve(1_600)
        .expect_err("2500 + 1600 > 4000 scoped cap");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: 4_100,
            max: 4_000,
        }
    ));

    // Zero-byte reservation from scoped handle still enforces scoped cap on resize!
    let mut r_zero = scoped.try_reserve(0).expect("0-byte reservation");
    assert!(r_zero.resize(1_600).is_err());
    r_zero.resize(1_500).expect("2500 + 1500 == 4000 succeeds");
    assert_eq!(parent.current_bytes(), 4_000);
    assert_eq!(parent.peak_bytes(), 4_000);
    assert_eq!(scoped.peak_bytes(), 4_000);

    // Absorb keeps shared Arc and narrows effective cap to min(self.cap, other.cap).
    let mut r_combined = r_parent;
    r_combined.absorb(r_zero);
    assert_eq!(r_combined.bytes(), 4_000);
    assert!(
        r_combined.resize(4_001).is_err(),
        "absorbed reservation must keep tighter 4000 cap"
    );

    drop(r_combined);
    assert_eq!(parent.current_bytes(), 0);
    assert_eq!(scoped.current_bytes(), 0);
    assert_eq!(parent.peak_bytes(), 4_000);
}

#[test]
fn mcp_tool_result_strict_shape() {
    let ok_payload = McpStructuredContent::Custom(BTreeMap::from([(
        "nodeId".into(),
        PropertyValue::String("screen.home".into()),
    )]));
    let ok = McpToolResult::ok("Rendered home", ok_payload.clone());
    assert!(!ok.is_error());
    assert!(ok.has_text_content());
    assert_eq!(ok.structured_content(), &ok_payload);
    let ok_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&ok).expect("serialize ok"))
            .expect("parse ok json");
    assert_eq!(ok_val["isError"], serde_json::json!(false));
    let ok_content = ok_val["content"].as_array().expect("ok content array");
    assert!(!ok_content.is_empty());
    assert!(
        ok_content
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "Rendered home")
    );
    assert_eq!(
        ok_val.get("structuredContent"),
        Some(&serde_json::json!({ "nodeId": "screen.home" }))
    );

    let ok_img_payload = McpStructuredContent::Custom(BTreeMap::from([
        ("width".into(), PropertyValue::Uint(1280)),
        ("height".into(), PropertyValue::Uint(720)),
    ]));
    let ok_img = McpToolResult::ok_with_blocks(
        "Screenshot ready",
        vec![McpContentBlock::Image {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
        }],
        ok_img_payload.clone(),
    );
    assert!(!ok_img.is_error());
    assert!(ok_img.has_text_content());
    assert_eq!(ok_img.content().len(), 2);
    assert_eq!(ok_img.structured_content(), &ok_img_payload);

    let err = McpToolResult::err(ErrorCode::NotFound, "node missing");
    assert!(err.is_error());
    assert!(err.has_text_content());
    let err_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&err).expect("serialize err"))
            .expect("parse err json");
    assert_eq!(err_val["isError"], serde_json::json!(true));
    let err_content = err_val["content"].as_array().expect("err content array");
    assert!(!err_content.is_empty());
    assert!(
        err_content
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "node missing")
    );
    assert_eq!(
        err_val.get("structuredContent"),
        Some(&serde_json::json!({
            "error": {
                "code": "NOT_FOUND",
                "message": "node missing",
            }
        }))
    );

    let def = McpToolResult::default();
    assert!(!def.is_error());
    assert!(def.has_text_content());
    for invalid in [
        r#"{"isError":false,"content":[{"type":"text","text":"missing structured"}]}"#,
        r#"{"isError":false,"content":[],"structuredContent":{}}"#,
        r#"{"isError":true,"content":[],"structuredContent":{"error":{"code":"NOT_FOUND"}}}"#,
        r#"{"isError":false,"content":[{"type":"text","text":""}],"structuredContent":{}}"#,
        r#"{"isError":false,"content":[{"type":"image","data":"AAAA","mimeType":"image/png"}],"structuredContent":{"width":10}}"#,
    ] {
        assert!(
            serde_json::from_str::<McpToolResult>(invalid).is_err(),
            "expected invalid McpToolResult JSON to fail: {invalid}"
        );
    }
}

#[test]
fn typed_mcp_jsonrpc_structured_empty_first_and_schema_contracts() {
    // JsonRpcId accepts null/int/uint/string and rejects bool/float/array/object.
    assert_eq!(
        serde_json::from_str::<JsonRpcId>("null").expect("null id"),
        JsonRpcId::Null
    );
    assert_eq!(
        serde_json::from_str::<JsonRpcId>("-7").expect("neg int id"),
        JsonRpcId::Int(-7)
    );
    assert_eq!(
        serde_json::from_str::<JsonRpcId>("42").expect("uint id"),
        JsonRpcId::Uint(42)
    );
    assert_eq!(
        serde_json::from_str::<JsonRpcId>(r#""req-1""#).expect("str id"),
        JsonRpcId::String("req-1".into())
    );
    for bad in ["true", "1.5", "[]", "{}"] {
        assert!(
            serde_json::from_str::<JsonRpcId>(bad).is_err(),
            "expected invalid JsonRpcId to fail: {bad}"
        );
    }

    // McpRequest: absent id vs explicit id:null, params-before-method, -32700 vs -32600.
    let notif = TypedMcpRequest::parse_json_str(
        r#"{"params":{"arguments":{"file":"a.akdesign"},"name":"get_metadata"},"method":"tools/call","jsonrpc":"2.0"}"#,
    )
    .expect("notification with params before method");
    assert_eq!(notif.id, None);
    assert!(
        matches!(notif.params, Some(McpRequestParams::ToolsCall(ref tc)) if tc.name == "get_metadata")
    );

    let explicit_null =
        TypedMcpRequest::parse_json_str(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#)
            .expect("explicit null id");
    assert_eq!(explicit_null.id, Some(JsonRpcId::Null));

    assert!(matches!(
        TypedMcpRequest::parse_json_str("{bad json"),
        Err(McpRequestParseError::ParseError(_))
    ));
    assert!(matches!(
        TypedMcpRequest::parse_json_str(r#"{"jsonrpc":"1.0","id":9,"method":"ping"}"#),
        Err(McpRequestParseError::InvalidRequest {
            id: Some(JsonRpcId::Uint(9)),
            ..
        })
    ));

    // McpStructuredContent: Empty MUST match `{}` FIRST before CodeConnectMap AND Custom!
    let empty_rt: McpStructuredContent =
        serde_json::from_str("{}").expect("deserialize empty object");
    assert_eq!(empty_rt, McpStructuredContent::Empty(EmptyObject {}));

    let cc_json =
        r#"{"btn.primary":{"source":"src/btn.rs","componentName":"Button","label":"gpui"}}"#;
    let cc_rt: McpStructuredContent =
        serde_json::from_str(cc_json).expect("deserialize CodeConnectMap");
    assert_eq!(
        cc_rt,
        McpStructuredContent::CodeConnectMap(BTreeMap::from([(
            "btn.primary".into(),
            McpCodeConnectEntry {
                source: "src/btn.rs".into(),
                component_name: "Button".into(),
                label: "gpui".into(),
            }
        )]))
    );

    let custom_rt: McpStructuredContent =
        serde_json::from_str(r#"{"status":"ok"}"#).expect("deserialize Custom");
    assert_eq!(
        custom_rt,
        McpStructuredContent::Custom(BTreeMap::from([(
            "status".into(),
            PropertyValue::String("ok".into())
        )]))
    );

    let meta = McpStructuredContent::Metadata(McpMetadataContent {
        xml: "<page/>".into(),
        file: "a.akdesign".into(),
        node_id: None,
    });
    let meta_rt: McpStructuredContent =
        serde_json::from_str(&serde_json::to_string(&meta).expect("ser meta")).expect("de meta");
    assert_eq!(meta_rt, meta);

    let verify_params: VerifyDesignParams =
        serde_json::from_str(r#"{"mode":"diff_pixels","target":"ref.png"}"#)
            .expect("verify params");
    assert_eq!(verify_params.mode_str(), "diff_pixels");

    // Typed schema round-trip.
    let payload = McpToolsListPayload {
        tools: vec![ToolSchema {
            name: "verify_design".into(),
            description: "Verify".into(),
            input_schema: InputSchema {
                schema_type: "object".into(),
                properties: BTreeMap::from([("file".into(), PropertySchema::string())]),
                required: vec!["file".into()],
                additional_properties: false,
                all_of: vec![ConditionalSchema {
                    if_clause: ConditionalIf::const_field("mode", "diff_pixels"),
                    then_clause: ConditionalThen {
                        required: vec!["target".into()],
                        properties: BTreeMap::from([("base".into(), false)]),
                    },
                }],
            },
        }],
    };
    let payload_rt: McpToolsListPayload =
        serde_json::from_str(&serde_json::to_string(&payload).expect("ser schema"))
            .expect("de schema");
    assert_eq!(payload_rt, payload);
    let grouped = GroupedToolSchema {
        name: "akort.design".into(),
        description: "Grouped".into(),
        input_schema: InputSchema::object(BTreeMap::new(), Vec::new()),
    };
    assert_eq!(ToolSchema::from(grouped).name, "akort.design");
}

#[test]
fn mcp_screenshot_diagnostics_typed_and_empty_object_strict() {
    let shot = McpScreenshotContent {
        file: "a.akdesign".into(),
        node_id: Some("screen.home".into()),
        compiled_fig_path: Some("out.fig".into()),
        compiled_fig_in_memory: false,
        compiled_fig_sha256: "abc".into(),
        png_sha256: "def".into(),
        width: 1280,
        height: 720,
        scale_applied: 2.0,
        cache_hit: true,
        blur_kernel: None,
        dither: None,
        diagnostics: vec![CapabilityDiagnostic {
            code: "UNSUPPORTED_BLEND".into(),
            node_id: Some("n1".into()),
            message: "blend mode approximated".into(),
        }],
    };
    let shot_json = serde_json::to_string(&shot).expect("serialize screenshot");
    let shot_val: serde_json::Value =
        serde_json::from_str(&shot_json).expect("parse screenshot json");
    let diags = shot_val["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["code"], "UNSUPPORTED_BLEND");
    assert_eq!(diags[0]["node_id"], "n1");
    assert_eq!(diags[0]["message"], "blend mode approximated");
    let shot_rt: McpStructuredContent =
        serde_json::from_str(&shot_json).expect("deserialize screenshot structured content");
    assert!(
        matches!(shot_rt, McpStructuredContent::Screenshot(ref s) if s == &shot),
        "expected McpStructuredContent::Screenshot, got {shot_rt:?}"
    );

    assert_eq!(
        serde_json::from_str::<EmptyObject>("{}").expect("empty object"),
        EmptyObject {}
    );
    assert_eq!(
        serde_json::from_str::<McpStructuredContent>("{}").expect("structured empty"),
        McpStructuredContent::Empty(EmptyObject {})
    );
    assert_eq!(
        serde_json::from_str::<McpResponseResult>("{}").expect("response empty"),
        McpResponseResult::Empty(EmptyObject {})
    );
    for invalid in ["[]", r#"{"a":1}"#, "null", "0", r#""x""#] {
        assert!(
            serde_json::from_str::<EmptyObject>(invalid).is_err(),
            "expected EmptyObject to reject {invalid}"
        );
    }
    assert!(
        serde_json::from_str::<McpStructuredContent>("[]").is_err(),
        "expected McpStructuredContent to reject []"
    );
    assert!(
        serde_json::from_str::<McpResponseResult>("[]").is_err(),
        "expected McpResponseResult to reject []"
    );
}

#[test]
fn mcp_request_unified_envelope_duplicates_neg_zero_and_tool_result_strict() {
    let reordered = r#"{"params":{"arguments":{"file":"a.akdesign"},"name":"get_metadata"},"method":"tools/call","jsonrpc":"2.0"}"#;
    let r_str = TypedMcpRequest::parse_json_str(reordered).expect("parse_json_str reordered");
    let r_slice =
        TypedMcpRequest::parse_json_slice(reordered.as_bytes()).expect("parse_json_slice");
    let r_de: TypedMcpRequest = serde_json::from_str(reordered).expect("serde_json reordered");
    assert_eq!(r_str, r_slice);
    assert_eq!(r_slice, r_de);

    for (field, payload, expected_id) in [
        (
            "jsonrpc",
            r#"{"jsonrpc":"2.0","jsonrpc":"2.0","id":7,"method":"ping"}"#,
            Some(JsonRpcId::Uint(7)),
        ),
        (
            "id",
            r#"{"jsonrpc":"2.0","id":7,"id":8,"method":"ping"}"#,
            None,
        ),
        (
            "method",
            r#"{"jsonrpc":"2.0","id":7,"method":"ping","method":"pong"}"#,
            Some(JsonRpcId::Uint(7)),
        ),
        (
            "params",
            r#"{"jsonrpc":"2.0","id":7,"method":"ping","params":{},"params":{}}"#,
            Some(JsonRpcId::Uint(7)),
        ),
    ] {
        let err_str = TypedMcpRequest::parse_json_str(payload).expect_err("dup str");
        let err_slice =
            TypedMcpRequest::parse_json_slice(payload.as_bytes()).expect_err("dup slice");
        let err_de = serde_json::from_str::<TypedMcpRequest>(payload).expect_err("dup de");
        assert!(
            matches!(err_str, McpRequestParseError::InvalidRequest { ref id, ref message } if *id == expected_id && message.contains(field)),
            "parse_json_str unexpected error for duplicate {field}: {err_str:?}"
        );
        assert_eq!(err_str, err_slice);
        assert!(
            err_de.to_string().contains("duplicate field"),
            "serde_json unexpected error for duplicate {field}: {err_de}"
        );
    }

    for non_obj in ["[]", "123"] {
        assert!(matches!(
            TypedMcpRequest::parse_json_str(non_obj),
            Err(McpRequestParseError::InvalidRequest { id: None, .. })
        ));
        assert!(matches!(
            TypedMcpRequest::parse_json_slice(non_obj.as_bytes()),
            Err(McpRequestParseError::InvalidRequest { id: None, .. })
        ));
        assert!(serde_json::from_str::<TypedMcpRequest>(non_obj).is_err());
    }
    assert!(matches!(
        TypedMcpRequest::parse_json_str("[1, bad]"),
        Err(McpRequestParseError::ParseError(_))
    ));
    assert!(matches!(
        TypedMcpRequest::parse_json_slice(b"[1, bad]"),
        Err(McpRequestParseError::ParseError(_))
    ));

    for neg_zero in [
        r#"{"jsonrpc":"2.0","id":-0,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","\u0069d":-0,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","params":{"nested":{"id":-0.0,"s":"{\"id\":-0}","arr":[1,{"id":-0}]}},"method":"ping","id":-0}"#,
    ] {
        let req_str = TypedMcpRequest::parse_json_str(neg_zero).expect("str accepts -0");
        let req_slice =
            TypedMcpRequest::parse_json_slice(neg_zero.as_bytes()).expect("slice accepts -0");
        assert_eq!(req_str.id, Some(JsonRpcId::Int(0)));
        assert_eq!(req_slice.id, Some(JsonRpcId::Int(0)));
    }
    assert!(matches!(
        TypedMcpRequest::parse_json_str(r#"{"jsonrpc":"1.0","id":-0,"method":"ping"}"#),
        Err(McpRequestParseError::InvalidRequest {
            id: Some(JsonRpcId::Int(0)),
            ..
        })
    ));
    assert!(matches!(
        TypedMcpRequest::parse_json_slice(br#"{"jsonrpc":"1.0","id":-0,"method":"ping"}"#),
        Err(McpRequestParseError::InvalidRequest {
            id: Some(JsonRpcId::Int(0)),
            ..
        })
    ));
    assert!(
        serde_json::from_str::<TypedMcpRequest>(r#"{"jsonrpc":"2.0","id":-0,"method":"ping"}"#)
            .is_err()
    );

    for bad_num in ["-0.0", "0.0", "1.0", "1e2", "-0e0"] {
        let payload = format!(r#"{{"jsonrpc":"2.0","id":{bad_num},"method":"ping"}}"#);
        assert!(
            matches!(
                TypedMcpRequest::parse_json_str(&payload),
                Err(McpRequestParseError::InvalidRequest { id: None, .. })
            ),
            "parse_json_str must reject id {bad_num}"
        );
        assert!(
            matches!(
                TypedMcpRequest::parse_json_slice(payload.as_bytes()),
                Err(McpRequestParseError::InvalidRequest { id: None, .. })
            ),
            "parse_json_slice must reject id {bad_num}"
        );
    }

    let std_tool_json =
        r#"{"isError":false,"content":[{"type":"text","text":"ok"}],"structuredContent":{"k":1}}"#;
    let std_res: McpResponseResult =
        serde_json::from_str(std_tool_json).expect("standard tool result");
    assert!(matches!(std_res, McpResponseResult::ToolCall(_)));

    let ext_tool_json = r#"{"isError":false,"content":[{"type":"text","text":"ok"}],"structuredContent":{"k":1},"_meta":{"trace":"abc"}}"#;
    let ext_res: McpResponseResult =
        serde_json::from_str(ext_tool_json).expect("extended tool-like result");
    assert!(
        matches!(ext_res, McpResponseResult::Custom(_)),
        "expected Custom for extended tool result, got {ext_res:?}"
    );
    let ext_rt_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&ext_res).expect("re-serialize custom"))
            .expect("parse re-serialized custom");
    let ext_orig_val: serde_json::Value =
        serde_json::from_str(ext_tool_json).expect("parse original extended json");
    assert_eq!(ext_rt_val, ext_orig_val);
}

#[test]
fn reservation_handle_drop_clear_clone_and_ir_equality() {
    let budget = RequestMemoryBudget::new(16 * 1024);
    let r1 = budget.try_reserve(1024).expect("reserve 1024");
    let r2 = budget.try_reserve(2048).expect("reserve 2048");
    let r3 = budget.try_reserve(512).expect("reserve 512");
    assert_eq!(budget.current_bytes(), 3584);

    let mut h1 = limits::ReservationHandle::from_reservation(r1);
    h1.push(r2);
    let h2 = limits::ReservationHandle::from_reservation(r3);
    h1.extend(h2);
    assert!(!h1.is_empty());
    assert_eq!(h1.reserved_bytes(), 3584);

    let h1_clone = h1.clone();
    assert_eq!(h1, limits::ReservationHandle::empty());

    h1.clear();
    assert!(h1.is_empty());
    assert_eq!(h1.reserved_bytes(), 0);
    assert_eq!(budget.current_bytes(), 3584);

    drop(h1_clone);
    assert_eq!(budget.current_bytes(), 0);

    let r4 = budget.try_reserve(4096).expect("reserve 4096");
    let img_with_guard = RgbaImage {
        width: 2,
        height: 2,
        pixels: vec![0; 16],
        budget_guard: limits::ReservationHandle::from_reservation(r4),
    };
    let img_plain = RgbaImage {
        width: 2,
        height: 2,
        pixels: vec![0; 16],
        budget_guard: limits::ReservationHandle::empty(),
    };
    assert_eq!(img_with_guard, img_plain);
    let img_json = serde_json::to_string(&img_with_guard).expect("serialize RgbaImage");
    assert!(!img_json.contains("budget_guard"));
    let img_rt: RgbaImage = serde_json::from_str(&img_json).expect("deserialize RgbaImage");
    assert!(img_rt.budget_guard.is_empty());
    assert_eq!(budget.current_bytes(), 4096);
    drop(img_with_guard);
    assert_eq!(budget.current_bytes(), 0);

    let mut store = AssetStore::new();
    let r5 = budget.try_reserve(300).expect("reserve 300");
    let r6 = budget.try_reserve(700).expect("reserve 700");
    store.attach_reservation(r5);
    store.insert_with_reservation(
        "deadbeef",
        vec![1, 2, 3],
        AssetSnapshot {
            sha256: "deadbeef".into(),
            ext: "png".into(),
            width: Some(1),
            height: Some(1),
            byte_len: 3,
        },
        r6,
    );
    assert_eq!(store.budget_guard.reserved_bytes(), 1000);
    assert_eq!(budget.current_bytes(), 1000);
    drop(store);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn estimate_image_decode_scratch_and_total_bytes_contracts() {
    use limits::{
        ImageDecodeFormat, estimate_image_decode_scratch_bytes, estimate_image_decode_total_bytes,
    };

    let (w, h, encoded_len) = (1000, 1000, 128 * 1024);
    let rgba_bytes = (w as usize) * (h as usize) * 4;

    let prog_jpeg = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        w,
        h,
        encoded_len,
    )
    .expect("progressive jpeg scratch");
    let base_jpeg = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::Jpeg { progressive: false },
        w,
        h,
        encoded_len,
    )
    .expect("baseline jpeg scratch");
    assert!(prog_jpeg >= (w as usize) * (h as usize) * 8);
    assert!(base_jpeg >= (w as usize) * (h as usize) * 3);
    assert!(prog_jpeg > base_jpeg);

    let webp_alpha = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::WebP { has_alpha: true },
        w,
        h,
        encoded_len,
    )
    .expect("webp alpha scratch");
    let webp_opaque = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::WebP { has_alpha: false },
        w,
        h,
        encoded_len,
    )
    .expect("webp opaque scratch");
    assert!(webp_alpha >= (w as usize) * (h as usize) * 6);
    assert!(webp_opaque >= (w as usize) * (h as usize) * 4);
    assert!(webp_alpha > webp_opaque);

    let png_scratch =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, w, h, encoded_len)
            .expect("png scratch");
    assert!(png_scratch >= rgba_bytes + 64 * 1024);

    let unknown_scratch =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Unknown, w, h, encoded_len)
            .expect("unknown scratch");
    assert!(unknown_scratch >= prog_jpeg);
    assert!(unknown_scratch >= webp_alpha);
    assert!(unknown_scratch >= png_scratch);

    let prog_total = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        w,
        h,
        encoded_len,
    )
    .expect("progressive jpeg total");
    assert_eq!(prog_total, encoded_len + prog_jpeg + rgba_bytes);

    assert_eq!(
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, 0, 100, encoded_len),
        Some(0)
    );
    assert_eq!(
        estimate_image_decode_scratch_bytes(
            ImageDecodeFormat::Jpeg { progressive: true },
            u32::MAX,
            u32::MAX,
            0,
        ),
        None
    );
    assert_eq!(
        estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, usize::MAX),
        None
    );
}

#[test]
fn mcp_followups_utf8_object_only_and_nested_content_strictness() {
    // F19: Invalid UTF-8 in ignored JSON values is rejected across both slice and serde entry points
    let bad_extra: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"extra\":\"\xff\"}";
    assert!(matches!(
        TypedMcpRequest::parse_json_slice(bad_extra),
        Err(McpRequestParseError::ParseError(_))
    ));
    assert!(serde_json::from_slice::<TypedMcpRequest>(bad_extra).is_err());

    let bad_array: &[u8] = b"[\"\xff\"]";
    assert!(matches!(
        TypedMcpRequest::parse_json_slice(bad_array),
        Err(McpRequestParseError::ParseError(_))
    ));
    assert!(serde_json::from_slice::<TypedMcpRequest>(bad_array).is_err());

    // F20 & F23: Positional arrays (with all required fields) must never deserialize into MCP result enums
    assert!(serde_json::from_str::<McpStructuredContent>(r#"["<xml/>","a.fig",null]"#).is_err());
    assert!(
        serde_json::from_str::<McpResponseResult>(
            r#"["2025-03-26",{"tools":{"listChanged":false}},{"name":"a","version":"1"}]"#
        )
        .is_err()
    );

    // F22: Single-pass MapAccessDeserializer must preserve exact f64 bit patterns without double-parse drift
    let probe_json = r#"{"metric":6.9908432209997421e-8}"#;
    let expected_f64: f64 = serde_json::from_str("6.9908432209997421e-8").expect("expected f64");
    let structured_probe: McpStructuredContent =
        serde_json::from_str(probe_json).expect("de structured probe");
    match structured_probe {
        McpStructuredContent::Custom(map) => match map.get("metric") {
            Some(PropertyValue::Float(v)) => assert_eq!(v.to_bits(), expected_f64.to_bits()),
            other => panic!("expected exact float, got {other:?}"),
        },
        other => panic!("expected Custom, got {other:?}"),
    }
    let result_probe: McpResponseResult =
        serde_json::from_str(probe_json).expect("de response result probe");
    match result_probe {
        McpResponseResult::Custom(map) => match map.get("metric") {
            Some(PropertyValue::Float(v)) => assert_eq!(v.to_bits(), expected_f64.to_bits()),
            other => panic!("expected exact float, got {other:?}"),
        },
        other => panic!("expected Custom, got {other:?}"),
    }

    // F21: Unknown fields nested inside content blocks must fall through to Custom without loss
    let nested_ext = serde_json::json!({
        "isError": false,
        "content": [{"type": "text", "text": "ok", "annotations": {"audience": ["user"]}}],
        "structuredContent": {}
    })
    .to_string();
    let res: McpResponseResult = serde_json::from_str(&nested_ext).expect("de nested ext");
    assert!(matches!(res, McpResponseResult::Custom(_)));
    let rt: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&res).expect("ser nested ext"))
            .expect("parse nested ext rt");
    assert_eq!(rt["content"][0]["annotations"]["audience"][0], "user");

    // F25: ToolCall structuredContent must decode single-pass without float reparsing drift
    let f25_json = r#"{"jsonrpc":"2.0","id":7,"result":{"isError":false,"content":[{"type":"text","text":"ok"}],"structuredContent":{"nested":{"metric":6.9908432209997421e-8}}}}"#;
    let f25_resp: TypedMcpResponse = serde_json::from_str(f25_json).expect("de f25 McpResponse");
    match f25_resp.result {
        Some(McpResponseResult::ToolCall(res)) => match res.structured_content() {
            McpStructuredContent::Custom(map) => {
                match map.get("nested").and_then(|v| v.get("metric")) {
                    Some(PropertyValue::Float(v)) => {
                        assert_eq!(v.to_bits(), expected_f64.to_bits())
                    }
                    other => panic!("expected exact nested float, got {other:?}"),
                }
            }
            other => panic!("expected Custom structuredContent, got {other:?}"),
        },
        other => panic!("expected ToolCall result, got {other:?}"),
    }
}
