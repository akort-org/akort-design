# akort-design

Standalone pure-Rust headless UI design engine, `.akdesign` DSL compiler, lossless binary `.fig` importer/exporter, deterministic GPU (`wgpu`/WGSL) and CPU rasterizer + SVG renderer, linter, visual/structural diff engine, Git VCS toolkit, and read-only Figma-compatible MCP server.

## Figma Render Parity (`v1.1.0`)

Measured strictly at **`--threshold 0 --no-ignore-aa`** (exact straight-RGBA bytes, **zero pixel masks**) against Figma desktop exports across six real-world design systems (`2,614` clean screens, `1,006,969,395` pixels):

| Design System | Scale | Clean Screens | Byte-Exact Screens | Changed Pixels / Total Pixels |
|---|---:|---:|---:|---:|
| Umcode | `1×` | `18` | `0` | `313 / 23,273,184` |
| Vesuvite | `1×` | `12` | `5` | `60 / 15,552,000` |
| IBM Carbon v11 | `1×` | `85` | `27` | `576 / 123,570,603` |
| DashStack | `2×` | `103` | `8` | `3,370 / 634,809,600` |
| Material 3 | `1×` | `373` | `296` | `5,067 / 125,806,514` |
| Figma Simple Design System (SDS) | `1×` | `2,023` | `1,953` | `3,079 / 83,957,494` |
| **Total** | — | **`2,614`** | **`2,289`** | **`12,465 / 1,006,969,395`** |

- **Excluded external-source screens (not in the clean table above):** `62` screens (`71,193` masked px) are excluded solely because of non-reproducible external inputs: `5` screens with Apple-proprietary emoji artwork (vs bundled Noto emoji: `1` Vesuvite, `4` SDS) and `57` screens whose stored `.fig` `derivedTextData` is stale and silently re-kerned/re-wrapped by Figma at export (`54` Material 3, `3` SDS). `240` additional SDS targets whose reference PNGs came from Figma's REST API rather than desktop Export are tracked separately.
- **Cross-hardware byte determinism:** **NVIDIA RTX 4090**, **AMD RADV (Ryzen iGPU)**, and the **pure CPU** renderer produce **`0` differing straight-RGBA bytes** across all `3,092 / 3,092` real screens, calibration sheets, and stress sheets.
- **Remaining `12,465` pixels (`6,806` Figma-side / `5,659` remaining):**
  - **Figma's own bugs & GPU float artifacts (`6,806` px):** `3,370` px DashStack `f32` Loop-Blinn cubic cancellation noise, `2,713` px Material 3 GPU `r=3` lattice blur tie-breaking, and `723` px from Figma's un-cleared GPU scratch-texture leak on outer shadow rows.
  - **Remaining renderer differences (`5,659` px):** `2,436` px SDS round-clip glass outer edges, `672` px two focused Material 3 chips, and `2,551` px scattered single-pixel edge/corner bytes across `1,006,969,395` pixels.

### Newer Figma Effects (`v1.1.0`)

All newer Figma effect payloads survive `.fig ↔ .akdesign` import and compilation losslessly. Every unsupported or approximate case emits an explicit structured diagnostic (no silent fallbacks):

- **Rendered:** Liquid Glass (rounded rectangles), variable-width strokes (straight lines, curves, closed paths, inside alignment), progressive blur (upright layers), and wavering/dynamic strokes (`mt19937` PRNG seeded from `strokeSeed`).
- **Preserved with warning (not yet rendered):** Noise and Texture effects stay switched off in `v1.1.0` (awaiting full seed-derivation rules) and emit explicit diagnostics when encountered; glass on ellipses/stars, rotated progressive blurs, round caps on thinning variable-width strokes, and very fine wavering steps also emit explicit warnings.

### Lossless `.fig ↔ .akdesign` Round-Tripping

Under `--large-file` (`100,000` nodes / `256 MB`), **5 of 6** full real-world kits round-trip `.fig → .akdesign → .fig` with identical nodes: Material 3 (`91,485` nodes), DashStack (`40,920`), Umcode (`10,765`), SDS (`9,676`), and Vesuvite (`2,915`). IBM Carbon v11 (`187,757` nodes) exceeds the `100,000`-node cap.

## Capabilities

- **`.akdesign` native format:** Static, design-only declarative syntax (zero scripting, expressions, or control flow) with semantic IDs, design tokens, multi-mode theme overlays, and Code Connect mappings.
- **`.fig` Kiwi binary codec:** Deterministic pure-Rust reader and writer (`flate2` `rust_backend` + `ruzstd`, SHA-1 image asset hashing) that opens directly in Figma.
- **Unified DisplayList + GPU / CPU / SVG renderers:** Single `DisplayList` recorded once and replayed across `wgpu`/WGSL GPU (`67M px` per-image cap), pure-Rust CPU (`33.5M px` cap), and SVG backends. Supports `--rounding <export|plugin>` (Figma desktop Export vs plugin `exportAsync`), `--blur-kernel <tent|gaussian>`, and `--dither <on|off>`.
- **Modular project layout:** Enforces acyclic folder-DAG rules (`tokens/`, `themes/`, `components/`, `screens/`, `pages/`, `preservation/`, `assets/`) inside a root-scoped `JailedFs` workspace jail.
- **Read-only Figma MCP (`akort-design mcp`):** Stdio JSON-RPC 2.0 server exposing `get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, and `verify_design`.
- **Git VCS toolkit (`akort-design vcs`):** Semantic `textconv`, three-way structural merge driver, recovery tools, and `install-git-drivers`.

## Installation

> **Note:** Nothing is published to crates.io, the Homebrew tap, AUR, or GitHub Releases yet; the install channels below become active once the first packaged release is published.

Prebuilt Linux `gnu` binaries require **`glibc >= 2.35`**. On older Linux systems or minimal containers, use the static CPU-only `x86_64-unknown-linux-musl` build (`--no-default-features`). The Vulkan loader is optional at runtime (loaded dynamically by the GPU backend; the pure-Rust CPU backend works without it). Building from source requires Rust **MSRV `1.100.1`** (edition `2024`).

### crates.io

```bash
cargo install akort-design --locked
# CPU-only (without wgpu):
cargo install akort-design --locked --no-default-features
```

### cargo-binstall

```bash
cargo binstall akort-design
```

### Homebrew (macOS & Linux)

```bash
brew install akort-org/tap/akort-design
```

### Arch Linux (AUR)

```bash
# Prebuilt binary (glibc >= 2.35)
yay -S akort-design-bin
# Or build from source
yay -S akort-design
```

### Nix (Flake)

```bash
nix run github:akort-org/akort-design -- --version
# Or install into your profile
nix profile install github:akort-org/akort-design
```

### Debian / Ubuntu (`.deb`)

Download `akort-design_<VERSION>-1_<amd64|arm64>.deb` from [GitHub Releases](https://github.com/akort-org/akort-design/releases):

```bash
VERSION=1.1.0 # the release you downloaded
sudo apt install "./akort-design_${VERSION}-1_amd64.deb"
```

### Fedora / RHEL / openSUSE (`.rpm`)

Download `akort-design-<VERSION>-1.<x86_64|aarch64>.rpm` from [GitHub Releases](https://github.com/akort-org/akort-design/releases):

```bash
VERSION=1.1.0 # the release you downloaded
sudo dnf install "./akort-design-${VERSION}-1.x86_64.rpm"
# openSUSE:
sudo zypper install "./akort-design-${VERSION}-1.x86_64.rpm"
```

### Alpine / Gentoo / Void

Package definitions live in [packaging/](packaging/) ([APKBUILD](packaging/alpine/APKBUILD), [ebuild](packaging/gentoo/akort-design-1.1.0.ebuild), [Void template](packaging/void/template)) and are not yet in the official repositories. See [packaging/README.md](packaging/README.md) for current toolchain status and maintainer instructions.

### Shell Installer (`curl`)

[`packaging/install.sh`](packaging/install.sh) verifies the archive against `SHA256SUMS.txt` and installs to `$HOME/.local/bin` by default:

```bash
# Latest release
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh | sh

# Inspect before running
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh -o install.sh
less install.sh
sh install.sh

# Pin a specific version
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh | sh -s -- --version 1.1.0

# Override target to the static CPU-only musl build (e.g., on glibc < 2.35)
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh | \
  AKORT_DESIGN_TARGET=x86_64-unknown-linux-musl sh
```

## Using as a Rust Library

Add `akort-design` to `Cargo.toml`:

```toml
[dependencies]
# Default: GPU (wgpu/WGSL) + CPU + SVG
akort-design = "1.1.0"

# CPU + SVG only (no wgpu dependency)
# akort-design = { version = "1.1.0", default-features = false }
```

Minimal prelude example:

```rust
use akort_design::prelude::*;

const SOURCE: &str = r#"
design "Status Card" version=1 {
  artboard "Card" id="card" w=240 h=100 fill=#0f172a layout=column p=16 gap=8 {
    text "Ready" id="card.title" font="Inter" weight=600 size=18 color=#f8fafc
  }
}
"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join("akort-design-readme-demo");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("card.akdesign"), SOURCE)?;

    let engine = DesignEngine::new(&dir)?;
    let fig = engine.compile_to_fig("card.akdesign", None, None)?;
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        ..RenderRequest::default()
    };
    let png = engine.render("card.akdesign", Some("card"), &req)?;
    let svg = engine.export_svg("card.akdesign", Some("card"), None, None)?;

    println!(
        "fig={} bytes, png={}x{} ({} bytes), svg={} bytes",
        fig.bytes_len,
        png.output.image.width,
        png.output.image.height,
        png.output.png_bytes.len(),
        svg.svg.len()
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
```

### Cargo Features

| Feature | Default | Behavior |
|---|---|---|
| `gpu` | Yes | Enables the `wgpu`/WGSL GPU backend (`RenderBackend::Gpu` and GPU selection under `RenderBackend::Auto`). |
| `wasm` | No | Enables `wasm-bindgen`, `wasm-bindgen-futures`, `web-sys`, and `js-sys` for `wasm32-unknown-unknown`. |
| `default-features = false` | — | Pure-Rust CPU rasterizer and SVG exporter only (`RenderBackend::Gpu` returns an error; `RenderBackend::Auto` falls back to CPU with a structured `CapabilityDiagnostic`). |

API documentation is published at [docs.rs/akort-design](https://docs.rs/akort-design). Runnable examples live in [examples/](examples/):

- [examples/inspect_design.rs](examples/inspect_design.rs) — `cargo run --example inspect_design --locked`
- [examples/compile_and_render.rs](examples/compile_and_render.rs) — `cargo run --example compile_and_render --locked`
- [examples/lint_and_diff.rs](examples/lint_and_diff.rs) — `cargo run --example lint_and_diff --locked`

## Quick Start

```bash
# Build from source (Rust edition 2024, MSRV 1.100.1)
cargo build --release --locked

# Render a .fig or .akdesign node to PNG (GPU with automatic CPU fallback)
akort-design render design.fig --node 1:2 --scale 2 --backend auto -o screen.png

# Load extra font directories (ahead of OPENPENCIL_FONT_DIRS) and pick an emoji font
akort-design render design.fig --node 1:2 --font-dir ./fonts --emoji noto -o screen.png

# Batch-render multiple nodes while loading the file and GPU once
akort-design render design.fig --node 1:2 --node 1:3 -o out/

# Import a .fig into a modular .akdesign project and build it back
akort-design import design.fig -o ./my-design --large-file
akort-design build ./my-design -o rebuilt.fig --large-file

# Exact byte-for-byte visual diff between two versions
akort-design diff base.fig head.fig --node 1:2 --visual --threshold 0 --no-ignore-aa

# Run a parity manifest against Figma reference PNGs
akort-design parity parity.toml --engine rust --backend gpu --rounding export

# Start the read-only Figma-compatible MCP server over stdio
akort-design mcp
```

### CLI Commands

```text
akort-design [--root DIR] [--json] [--large-file] <command> [options]

Commands:
  check | build (compile) | import | sync-back | extract | tokens
  fmt | lint | icons | render (export) | diff | watch | mcp | parity | vcs
```

### Fonts and Color Emoji

- **`--font-dir DIR`** (repeatable on `render`/`export`, `build`/`compile`, `check`, `lint`, `diff`, `watch`, `parity`, `mcp`): searches each directory recursively ahead of `OPENPENCIL_FONT_DIRS`, emitting `BuiltInFontReplaced` and `FontDirUnusable` diagnostics and scoping the compile cache key. In the Rust library API, set `DesignEngineConfig::font_dirs`.
- **`--emoji <auto|apple|noto|PATH>`** (on `render` PNG, `diff --visual`, `parity --engine rust`, `mcp`): selects the color emoji font (`auto` tries Apple Color Emoji, Noto Color Emoji, then other installed color fonts; `apple`, `noto`, or a font file path restrict rendering to that source only). Missing sources or glyphs emit `EmojiGlyphUnavailable` without silent fallback, and rendering with a non-Apple emoji font emits a once-per-run `EmojiFontNotFigma` diagnostic. Apple Color Emoji is proprietary and may not be redistributed; install or point to your own copy. In the Rust library API, set `DesignEngineConfig::emoji` or override per call via `RenderRequest::emoji`.

> **Breaking `.akdesign` syntax change in `v1.1.0`:** `line-height` now strictly requires an explicit unit (`24px`, `155%`, or `auto`). Unitless values (e.g. `line-height=24` or `line-height=1.55`) fail loudly at parse time with a fix hint; existing `v1.0.0` `.akdesign` files using bare pixel line-heights need `px` added.

## Engineering & Security Guarantees

- **Pure Rust & safe:** `[lints.rust] unsafe_code = "forbid"` across the crate; zero `*-sys` C/native bindings.
- **Typed IR & bounded files:** Zero `serde_json::Value` in `src/`; every Rust source file kept under `1,000` lines; explicit memory, node, surface, and image-dimension budgets.
- **Workspace jail:** Root-scoped `JailedFs` (`rustix` `openat` + `O_NOFOLLOW` on Unix; fail-closed where unsupported).
- **WASM target:** Library compiles cleanly for `wasm32-unknown-unknown` (`--no-default-features --features wasm`).
- **No silent fallbacks:** Missing assets, clamped bounds, downgraded quality, and unrendered features emit structured diagnostics.

## Toolchain

- Rust `edition = "2024"`, MSRV `1.100.1` (pinned in `rust-toolchain.toml` and `Cargo.toml`).

## Repository Layout

- `src/ir/`, `src/lang/`, `src/linker/`, `src/split_io/` — Typed IR, `.akdesign` parser/formatter, project linker, and modular project I/O.
- `src/kiwi/` — Lossless Figma Kiwi binary schema decoder/encoder and `.fig` archive compiler.
- `src/layout/`, `src/scene/`, `src/text_icons/`, `src/variables/` — Taffy layout engine, scene graph & component instance resolution, Cosmic Text shaping & bundled Lucide icons, and multi-mode variables.
- `src/raster/` — Shared `DisplayList`, exact Figma color/blur/glass/stroke math (`src/raster/exact/`), `wgpu`/WGSL GPU backend (`src/raster/gpu/`), pure-Rust CPU backend (`src/raster/cpu/`), and SVG exporter.
- `src/engine/`, `src/lint/`, `src/parity/`, `src/vcs/`, `src/mcp/`, `src/bin/` — High-level engine API, design linter, parity harness, Git drivers, MCP server, and CLI binary.
- `assets/` — Bundled fonts (`Inter`, `JetBrainsMono`), 105 Lucide SVG icons, and canonical Kiwi schema (`assets/kiwi/fig.kiwi.bin`).
- `examples/` — Runnable Rust library examples (`inspect_design`, `compile_and_render`, `lint_and_diff`).
- `packaging/`, `scripts/`, `flake.nix` — Distribution manifests, shell installer (`packaging/install.sh`), manifest sync tool (`scripts/update-packaging.py`), Nix flake, and maintainer guide ([packaging/README.md](packaging/README.md)).

## License

Licensed under the [MIT License](LICENSE). Third-party attributions and font/icon licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
