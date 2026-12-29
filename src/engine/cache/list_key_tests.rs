use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{ListKeyInput, build_identity, key_hex, list_request_key};
use crate::engine::{DesignEngineConfig, ListCacheMode, RenderRequest};
use crate::ir::{
    BlurKernel, BlurLook, CapabilityDiagnostic, ColorRgba, EmojiSource, FigmaRounding,
    RenderBackend, ThemeOverlay, VariableValue, ViewportSpec,
};
use crate::limits::DesignLimits;
use crate::text_icons::shaper::FontState;

struct OwnedKeyFixture {
    compiler_version: String,
    format_version: u32,
    gpu_feature: bool,
    program_identity: [u8; 32],
    file: String,
    node_id: Option<String>,
    request: RenderRequest,
    limits: DesignLimits,
    budget_cap: usize,
    raised_limits: Option<CapabilityDiagnostic>,
    manifest_sha256: Option<String>,
    font_state: FontState,
    emoji: EmojiSource,
    font_dirs: Vec<PathBuf>,
    noise_and_texture_enabled: bool,
}

impl OwnedKeyFixture {
    fn base() -> Self {
        let mut active_modes = BTreeMap::new();
        active_modes.insert("theme".to_owned(), "light".to_owned());
        let mut token_overrides = BTreeMap::new();
        token_overrides.insert("accent".to_owned(), VariableValue::Float(1.0));
        Self {
            compiler_version: "akort-design-1.2.0-r46".to_owned(),
            format_version: 1,
            gpu_feature: false,
            program_identity: [0x11; 32],
            file: "main.akdesign".to_owned(),
            node_id: Some("1:2".to_owned()),
            request: RenderRequest {
                overlay: Some(ThemeOverlay {
                    active_modes,
                    token_overrides,
                    theme_file: Some("themes/light.akdesign".to_owned()),
                }),
                viewport: Some(ViewportSpec {
                    name: Some("desktop".to_owned()),
                    width: 1440,
                    height: 900,
                    scale: 1.0,
                }),
                scale: 2.0,
                max_edge: Some(4096),
                background: Some(ColorRgba {
                    r: 1.0,
                    g: 0.5,
                    b: 0.25,
                    a: 1.0,
                }),
                backend: RenderBackend::Cpu,
                rounding: FigmaRounding::Export,
                look: BlurLook::DEFAULT,
                emoji: None,
                list_cache: ListCacheMode::ReadWrite,
            },
            limits: DesignLimits::default(),
            budget_cap: 512 * 1024 * 1024,
            raised_limits: None,
            manifest_sha256: Some("abc123".to_owned()),
            font_state: FontState {
                generation: 0,
                digest: "font-digest-0".to_owned(),
            },
            emoji: EmojiSource::Auto,
            font_dirs: Vec::new(),
            noise_and_texture_enabled: false,
        }
    }

    fn key(&self) -> [u8; 32] {
        let input = ListKeyInput {
            compiler_version: &self.compiler_version,
            format_version: self.format_version,
            gpu_feature: self.gpu_feature,
            program_identity: &self.program_identity,
            file: &self.file,
            node_id: self.node_id.as_deref(),
            request: &self.request,
            limits: &self.limits,
            budget_cap: self.budget_cap,
            raised_limits: self.raised_limits.as_ref(),
            manifest_sha256: self.manifest_sha256.as_deref(),
            font_state: &self.font_state,
            emoji: &self.emoji,
            font_dirs: &self.font_dirs,
            noise_and_texture_enabled: self.noise_and_texture_enabled,
        };
        list_request_key(&input)
    }
}

fn assert_must_miss(label: &str, mutate: impl FnOnce(&mut OwnedKeyFixture)) {
    let base = OwnedKeyFixture::base();
    let base_key = base.key();
    let mut changed = OwnedKeyFixture::base();
    mutate(&mut changed);
    assert_ne!(
        base_key,
        changed.key(),
        "expected request key to change when `{label}` changes"
    );
}

#[test]
fn list_key_is_deterministic_and_ignores_list_cache_mode() {
    let a = OwnedKeyFixture::base();
    let mut b = OwnedKeyFixture::base();
    b.request.list_cache = ListCacheMode::Off;
    assert_eq!(a.key(), b.key());
    assert_eq!(key_hex(&a.key()).len(), 64);
}

#[test]
fn list_key_must_miss_on_compiler_version() {
    assert_must_miss("compiler_version", |f| {
        f.compiler_version = "akort-design-1.2.0-r47".to_owned();
    });
}

#[test]
fn list_key_must_miss_on_format_version() {
    assert_must_miss("format_version", |f| f.format_version = 2);
}

#[test]
fn list_key_must_miss_on_gpu_feature() {
    assert_must_miss("gpu_feature", |f| f.gpu_feature = true);
}

#[test]
fn list_key_must_miss_on_program_identity() {
    assert_must_miss("program_identity", |f| f.program_identity[0] ^= 1);
}

#[test]
fn list_key_must_miss_on_file_path() {
    assert_must_miss("file", |f| f.file = "other.akdesign".to_owned());
}

#[test]
fn list_key_must_miss_on_node_id() {
    assert_must_miss("node_id Some -> other", |f| {
        f.node_id = Some("1:3".to_owned());
    });
    assert_must_miss("node_id Some -> None", |f| f.node_id = None);
}

#[test]
fn list_key_must_miss_on_render_parameters() {
    assert_must_miss("scale", |f| f.request.scale = 1.5);
    assert_must_miss("scale -0.0 vs +0.0", |f| {
        f.request.scale = 0.0;
        let pos_zero = f.key();
        f.request.scale = -0.0;
        assert_ne!(pos_zero, f.key());
    });
    assert_must_miss("max_edge value", |f| f.request.max_edge = Some(2048));
    assert_must_miss("max_edge None", |f| f.request.max_edge = None);
    assert_must_miss("background r", |f| {
        f.request.background.as_mut().unwrap().r = 0.9;
    });
    assert_must_miss("background None", |f| f.request.background = None);
    assert_must_miss("rounding", |f| f.request.rounding = FigmaRounding::Plugin);
    assert_must_miss("look.kernel", |f| {
        f.request.look.kernel = BlurKernel::Gaussian;
    });
    assert_must_miss("look.dither", |f| f.request.look.dither = false);
}

#[test]
fn list_key_must_miss_on_requested_backend() {
    assert_must_miss("backend Auto", |f| f.request.backend = RenderBackend::Auto);
    assert_must_miss("backend Gpu", |f| f.request.backend = RenderBackend::Gpu);
}

#[test]
fn list_key_must_miss_on_overlay_and_viewport() {
    assert_must_miss("overlay None", |f| f.request.overlay = None);
    assert_must_miss("overlay.active_modes", |f| {
        f.request
            .overlay
            .as_mut()
            .unwrap()
            .active_modes
            .insert("theme".to_owned(), "dark".to_owned());
    });
    assert_must_miss("overlay.token_overrides float", |f| {
        f.request
            .overlay
            .as_mut()
            .unwrap()
            .token_overrides
            .insert("accent".to_owned(), VariableValue::Float(2.0));
    });
    assert_must_miss("overlay.token_overrides color", |f| {
        f.request.overlay.as_mut().unwrap().token_overrides.insert(
            "accent".to_owned(),
            VariableValue::Color(ColorRgba {
                r: 0.1,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            }),
        );
    });
    assert_must_miss("overlay.token_overrides string", |f| {
        f.request
            .overlay
            .as_mut()
            .unwrap()
            .token_overrides
            .insert("accent".to_owned(), VariableValue::String("v".to_owned()));
    });
    assert_must_miss("overlay.token_overrides bool", |f| {
        f.request
            .overlay
            .as_mut()
            .unwrap()
            .token_overrides
            .insert("accent".to_owned(), VariableValue::Boolean(true));
    });
    assert_must_miss("overlay.token_overrides alias", |f| {
        f.request.overlay.as_mut().unwrap().token_overrides.insert(
            "accent".to_owned(),
            VariableValue::Alias {
                collection: "c".to_owned(),
                name: "n".to_owned(),
            },
        );
    });
    assert_must_miss("overlay.theme_file", |f| {
        f.request.overlay.as_mut().unwrap().theme_file = Some("themes/dark.akdesign".to_owned());
    });
    assert_must_miss("viewport None", |f| f.request.viewport = None);
    assert_must_miss("viewport.name", |f| {
        f.request.viewport.as_mut().unwrap().name = Some("mobile".to_owned());
    });
    assert_must_miss("viewport.width", |f| {
        f.request.viewport.as_mut().unwrap().width = 390;
    });
    assert_must_miss("viewport.height", |f| {
        f.request.viewport.as_mut().unwrap().height = 844;
    });
    assert_must_miss("viewport.scale", |f| {
        f.request.viewport.as_mut().unwrap().scale = 2.0;
    });
}

#[test]
fn list_key_must_miss_on_every_design_limit_budget_raised_and_manifest() {
    assert_must_miss("max_fig_input_bytes", |f| f.limits.max_fig_input_bytes += 1);
    assert_must_miss("max_zip_uncompressed_bytes", |f| {
        f.limits.max_zip_uncompressed_bytes += 1;
    });
    assert_must_miss("max_zip_entries", |f| f.limits.max_zip_entries += 1);
    assert_must_miss("max_kiwi_decompressed_bytes", |f| {
        f.limits.max_kiwi_decompressed_bytes -= 1;
    });
    assert_must_miss("max_zstd_window_bytes", |f| {
        f.limits.max_zstd_window_bytes += 1;
    });
    assert_must_miss("max_schema_defs", |f| f.limits.max_schema_defs += 1);
    assert_must_miss("max_node_changes", |f| f.limits.max_node_changes += 1);
    assert_must_miss("max_source_bytes", |f| f.limits.max_source_bytes += 1);
    assert_must_miss("max_ast_depth", |f| f.limits.max_ast_depth += 1);
    assert_must_miss("max_nodes", |f| f.limits.max_nodes += 1);
    assert_must_miss("max_artboards", |f| f.limits.max_artboards += 1);
    assert_must_miss("max_project_files", |f| f.limits.max_project_files += 1);
    assert_must_miss("max_project_total_bytes", |f| {
        f.limits.max_project_total_bytes += 1;
    });
    assert_must_miss("max_image_edge", |f| f.limits.max_image_edge -= 1);
    assert_must_miss("max_image_decoded_bytes", |f| {
        f.limits.max_image_decoded_bytes -= 1;
    });
    assert_must_miss("max_expanded_instances", |f| {
        f.limits.max_expanded_instances += 1;
    });
    assert_must_miss("max_instance_depth", |f| f.limits.max_instance_depth += 1);
    assert_must_miss("max_render_edge", |f| f.limits.max_render_edge -= 1);
    assert_must_miss("max_render_pixels", |f| f.limits.max_render_pixels -= 1);
    assert_must_miss("max_peak_request_bytes", |f| {
        f.limits.max_peak_request_bytes -= 1;
    });
    assert_must_miss("max_overlap_checks", |f| f.limits.max_overlap_checks += 1);
    assert_must_miss("max_overlap_reports", |f| f.limits.max_overlap_reports += 1);
    assert_must_miss("default_max_matrix", |f| f.limits.default_max_matrix += 1);
    assert_must_miss("max_mcp_request_bytes", |f| {
        f.limits.max_mcp_request_bytes += 1;
    });
    assert_must_miss("max_mcp_response_bytes", |f| {
        f.limits.max_mcp_response_bytes += 1;
    });
    assert_must_miss("max_inspector_json_bytes", |f| {
        f.limits.max_inspector_json_bytes -= 1;
    });
    assert_must_miss("max_inspector_depth", |f| f.limits.max_inspector_depth -= 1);
    assert_must_miss("max_fig_container_bytes", |f| {
        f.limits.max_fig_container_bytes = Some(1024);
    });
    assert_must_miss("max_kiwi_scan_bytes", |f| f.limits.max_kiwi_scan_bytes += 1);
    assert_must_miss("max_kiwi_scan_records", |f| {
        f.limits.max_kiwi_scan_records += 1;
    });
    assert_must_miss("budget_cap", |f| f.budget_cap -= 1024);
    assert_must_miss("raised_limits", |f| {
        f.raised_limits = Some(CapabilityDiagnostic {
            code: "ManifestLimitsRaised".to_owned(),
            node_id: None,
            message: "raised".to_owned(),
        });
    });
    assert_must_miss("manifest_sha256 value", |f| {
        f.manifest_sha256 = Some("def456".to_owned());
    });
    assert_must_miss("manifest_sha256 None", |f| f.manifest_sha256 = None);
}

#[test]
fn list_key_must_miss_on_font_state() {
    assert_must_miss("font_state.generation", |f| f.font_state.generation = 1);
    assert_must_miss("font_state.digest", |f| {
        f.font_state.digest = "font-digest-1".to_owned();
    });
}

#[test]
fn list_key_must_miss_on_emoji_source_and_font_dirs() {
    let file = |name: &str| EmojiSource::FontFile(PathBuf::from(name));
    assert_must_miss("emoji", |f| f.emoji = EmojiSource::Noto);
    assert_must_miss("emoji file", |f| f.emoji = file("a.ttf"));
    let with_file = |name| {
        let mut fixture = OwnedKeyFixture::base();
        fixture.emoji = file(name);
        fixture.key()
    };
    assert_ne!(with_file("a.ttf"), with_file("b.ttf"));
    assert_must_miss("font_dirs", |f| f.font_dirs = vec![PathBuf::from("fonts")]);
}

#[test]
fn a_request_without_an_emoji_source_takes_the_one_of_the_engine() {
    let peeked = crate::linker::PeekedManifestSnapshot {
        manifest_precondition: crate::ir::FilePrecondition::Absent,
        manifest_sha256: None,
        effective_limits: DesignLimits::default(),
        raised_limits: None,
    };
    let base = OwnedKeyFixture::base();
    let key = |of_engine: EmojiSource, of_request: Option<EmojiSource>| {
        let config = DesignEngineConfig {
            emoji: of_engine,
            ..DesignEngineConfig::default()
        };
        let request = RenderRequest {
            emoji: of_request,
            ..base.request.clone()
        };
        let identity = &base.program_identity;
        list_request_key(&ListKeyInput::from_peeked(
            identity,
            &base.file,
            None,
            &request,
            &peeked,
            base.budget_cap,
            &base.font_state,
            &config,
        ))
    };
    let (auto, noto) = (EmojiSource::Auto, EmojiSource::Noto);
    assert_eq!(
        key(noto.clone(), None),
        key(auto.clone(), Some(noto.clone()))
    );
    assert_ne!(key(noto, None), key(auto, None));
}

#[test]
fn list_key_must_miss_on_noise_and_texture_switch() {
    assert_must_miss("noise_and_texture_enabled", |f| {
        f.noise_and_texture_enabled = true;
    });
}

#[cfg(unix)]
#[test]
fn list_key_build_identity_is_stable_within_process() {
    let first = build_identity().expect("build identity on unix");
    let second = build_identity().expect("cached build identity on unix");
    assert_eq!(first, second);
    assert_ne!(first, [0u8; 32]);
}

#[cfg(unix)]
#[test]
fn engine_constructors_initialize_program_identity_before_binary_replacement() {
    use std::fs;
    use std::os::fd::OwnedFd;
    use std::sync::OnceLock;
    use std::sync::atomic::Ordering;

    use super::{ENGINE_INIT_CALLS, hash_unix_exe_metadata};
    use crate::engine::{DesignEngine, DesignEngineConfig};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let before_new = ENGINE_INIT_CALLS.load(Ordering::Relaxed);
    let _eng =
        DesignEngine::with_config(dir.path(), DesignEngineConfig::default()).expect("with_config");
    let after_new = ENGINE_INIT_CALLS.load(Ordering::Relaxed);
    assert!(
        after_new > before_new,
        "DesignEngine::with_config must invoke init_build_identity_for_engine"
    );

    let root_file = fs::File::open(dir.path()).expect("open root dir");
    let root_fd = OwnedFd::from(root_file);
    let _eng_fd = DesignEngine::from_verified_root_fd(
        dir.path().display().to_string(),
        root_fd,
        DesignEngineConfig::default(),
    )
    .expect("from_verified_root_fd");
    let after_fd = ENGINE_INIT_CALLS.load(Ordering::Relaxed);
    assert!(
        after_fd > after_new,
        "DesignEngine::from_verified_root_fd must invoke init_build_identity_for_engine"
    );

    // Capturing at construction pins build A's identity even if the path is atomically replaced before first render.
    let exe_path = dir.path().join("akort-bin");
    let replacement = dir.path().join("akort-bin.new");
    fs::write(&exe_path, b"build-a").expect("write build A");
    let meta_a = fs::metadata(&exe_path).expect("stat build A");
    let expected_a = hash_unix_exe_metadata(&meta_a);

    let slot: OnceLock<Result<[u8; 32], String>> = OnceLock::new();
    let capture = |path: &std::path::Path| {
        slot.get_or_init(|| {
            let meta = fs::metadata(path).map_err(|err| format!("stat failed: {err}"))?;
            Ok(hash_unix_exe_metadata(&meta))
        })
        .clone()
    };
    let _ = capture(&exe_path);

    fs::write(&replacement, b"build-b-longer").expect("write build B");
    fs::rename(&replacement, &exe_path).expect("atomic replace");
    let meta_b = fs::metadata(&exe_path).expect("stat build B");
    assert_ne!(hash_unix_exe_metadata(&meta_b), expected_a);
    assert_eq!(capture(&exe_path).expect("pinned identity"), expected_a);

    // An unreadable path stays a typed error for later cache lookups instead of failing construction.
    let err_slot: OnceLock<Result<[u8; 32], String>> = OnceLock::new();
    let missing = dir.path().join("missing-bin");
    let err = err_slot
        .get_or_init(|| {
            let meta = fs::metadata(&missing).map_err(|e| format!("stat failed: {e}"))?;
            Ok(hash_unix_exe_metadata(&meta))
        })
        .clone()
        .unwrap_err();
    assert!(err.contains("stat failed"));
}

#[test]
fn list_key_from_peeked_matches_explicit_input() {
    let base = OwnedKeyFixture::base();
    let peeked = crate::linker::PeekedManifestSnapshot {
        manifest_precondition: crate::ir::FilePrecondition::Absent,
        manifest_sha256: base.manifest_sha256.clone(),
        effective_limits: base.limits,
        raised_limits: base.raised_limits.clone(),
    };
    let config = DesignEngineConfig {
        emoji: base.emoji.clone(),
        font_dirs: base.font_dirs.clone(),
        ..DesignEngineConfig::default()
    };
    let from_peeked = ListKeyInput::from_peeked(
        &base.program_identity,
        &base.file,
        base.node_id.as_deref(),
        &base.request,
        &peeked,
        base.budget_cap,
        &base.font_state,
        &config,
    );
    let explicit = ListKeyInput {
        compiler_version: crate::engine::cache::COMPILER_VERSION,
        format_version: crate::raster::display_list::codec::DL_CACHE_FORMAT_VERSION,
        gpu_feature: cfg!(feature = "gpu"),
        program_identity: &base.program_identity,
        file: &base.file,
        node_id: base.node_id.as_deref(),
        request: &base.request,
        limits: &base.limits,
        budget_cap: base.budget_cap,
        raised_limits: base.raised_limits.as_ref(),
        manifest_sha256: base.manifest_sha256.as_deref(),
        font_state: &base.font_state,
        emoji: &base.emoji,
        font_dirs: &base.font_dirs,
        noise_and_texture_enabled: crate::raster::exact::noise_field::noise_and_texture_enabled(),
    };
    assert_eq!(list_request_key(&from_peeked), list_request_key(&explicit));
}
