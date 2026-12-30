# akort-design

Standalone pure-Rust headless UI design engine, `.akd` DSL compiler, lossless binary `.fig` importer/exporter, deterministic GPU (`wgpu`/WGSL) and CPU rasterizer + SVG renderer, linter, visual/structural diff engine, Git VCS toolkit, and read-only Figma-compatible MCP server.

## Figma Render Parity (`v1.2.0`)

Measured strictly at **`--threshold 0 --no-ignore-aa`** (exact straight-RGBA bytes, **zero pixel masks**) against Figma desktop exports across six real-world design systems (`2,676` screens, ~`1.04` billion pixels), on an RTX 4090:

| Design System | Scale | Screens | Wrong Pixels `v1.1.0` | Wrong Pixels `v1.2.0` |
|---|---:|---:|---:|---:|
| Umcode | `1×` | `18` | `313` | `313` |
| Vesuvite | `1×` | `13` | `78` | `78` |
| IBM Carbon v11 | `1×` | `85` | `576` | `576` |
| DashStack | `2×` | `103` | `3,370` | `3,369` |
| Material 3 | `1×` | `427` | `5,157` | `4,485` |
| Figma Simple Design System (SDS) | `1×` | `2,030` | `3,353` | `3,353` |
| **Total** | — | **`2,676`** | **`12,847`** | **`12,174`** |

`673` pixels were fixed and `0` broken against `v1.1.0`. (The `v1.1.0` README listed `12,465`, because it left `62` screens out of its table; the counts above include the unexcused pixels of those screens.)

- **Remaining `12,174` pixels:** `9,241` px are Figma's own renderer bugs and non-determinism (`f32` curve cancellation, `r=3` blur ties, uncleared GPU scratch textures), and `2,933` px are scattered sub-pixel differences of `±1` level. `2` px remain on the visual parity gate.
- **Excused external inputs (not counted above):** `71,193` px on `62` screens depend on inputs that cannot be reproduced: `5` screens with Apple-proprietary emoji artwork (`1` Vesuvite, `4` SDS) and `57` screens whose stored `.fig` `derivedTextData` is stale and silently re-kerned/re-wrapped by Figma at export (`54` Material 3, `3` SDS). `240` additional SDS targets whose reference PNGs came from Figma's REST API rather than desktop Export are tracked separately.
- **Cross-hardware byte determinism:** **NVIDIA RTX 4090**, **AMD RADV (Ryzen iGPU)**, and the **pure CPU** renderer produce **`0` differing straight-RGBA bytes** across all `3,092 / 3,092` real screens, calibration sheets, and stress sheets.

### Newer Figma Effects (`v1.2.0`)

All newer Figma effect payloads survive `.fig ↔ .akd` import and compilation losslessly. Every unsupported or approximate case emits an explicit structured diagnostic (no silent fallbacks):

- **Rendered:** Liquid Glass on rounded rectangles, ellipses, stars, and free shapes; variable-width strokes with their caps; wavering/dynamic strokes (`mt19937` PRNG seeded from `strokeSeed`); upright and rotated progressive blurs; strokes of a different width per side on rounded rectangles; and Noise and Texture, which `v1.1.0` skipped.
- **Rendered with a warning:** Figma's grain depends on the graphics card that draws it. Noise and Texture reproduce the grain of an RTX 4090 on every backend and report `NoiseEffectApproximated`. Strong glass reflections, bevels on free shapes, round caps on curved width profiles, and progressive blurs above `256` px at `1×` are not proven against Figma and report `GlassEffectApproximated`, `VariableStrokeWidthApproximated`, or `ProgressiveBlurApproximated`.

### Lossless `.fig ↔ .akd` Round-Tripping

Under `--large-file` (`100,000` nodes / `256 MB`), **5 of 6** full real-world kits round-trip `.fig → .akd → .fig` with identical nodes: Material 3 (`91,485` nodes), DashStack (`40,920`), Umcode (`10,765`), SDS (`9,676`), and Vesuvite (`2,915`). IBM Carbon v11 (`187,757` nodes) exceeds the `100,000`-node cap.

## Capabilities

- **`.akd` native format:** Static, design-only declarative syntax (zero scripting, expressions, or control flow) with semantic IDs, design tokens, multi-mode theme overlays, and Code Connect mappings. Older `.akdesign` files stay accepted everywhere; the manifest is `akdesign.toml`.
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
VERSION=1.2.0 # the release you downloaded
sudo apt install "./akort-design_${VERSION}-1_amd64.deb"
```

### Fedora / RHEL / openSUSE (`.rpm`)

Download `akort-design-<VERSION>-1.<x86_64|aarch64>.rpm` from [GitHub Releases](https://github.com/akort-org/akort-design/releases):

```bash
VERSION=1.2.0 # the release you downloaded
sudo dnf install "./akort-design-${VERSION}-1.x86_64.rpm"
# openSUSE:
sudo zypper install "./akort-design-${VERSION}-1.x86_64.rpm"
```

### Alpine / Gentoo / Void

Package definitions live in [packaging/](packaging/) ([APKBUILD](packaging/alpine/APKBUILD), [ebuild](packaging/gentoo/akort-design-1.2.0.ebuild), [Void template](packaging/void/template)) and are not yet in the official repositories. See [packaging/README.md](packaging/README.md) for current toolchain status and maintainer instructions.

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
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh | sh -s -- --version 1.2.0

# Override target to the static CPU-only musl build (e.g., on glibc < 2.35)
curl -fsSL https://raw.githubusercontent.com/akort-org/akort-design/main/packaging/install.sh | \
  AKORT_DESIGN_TARGET=x86_64-unknown-linux-musl sh
```

## Using as a Rust Library

Add `akort-design` to `Cargo.toml`:

```toml
[dependencies]
# Default: GPU (wgpu/WGSL) + CPU + SVG
akort-design = "1.2.0"

# CPU + SVG only (no wgpu dependency)
# akort-design = { version = "1.2.0", default-features = false }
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
    std::fs::write(dir.join("card.akd"), SOURCE)?;

    let engine = DesignEngine::new(&dir)?;
    let fig = engine.compile_to_fig("card.akd", None, None)?;
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        ..RenderRequest::default()
    };
    let png = engine.render("card.akd", Some("card"), &req)?;
    let svg = engine.export_svg("card.akd", Some("card"), None, None)?;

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

# Render a .fig or .akd node to PNG (GPU with automatic CPU fallback)
akort-design render design.fig --node 1:2 --scale 2 --backend auto -o screen.png

# Load extra font directories (ahead of OPENPENCIL_FONT_DIRS) and pick an emoji font
akort-design render design.fig --node 1:2 --font-dir ./fonts --emoji noto -o screen.png

# Batch-render multiple nodes while loading the file and GPU once
akort-design render design.fig --node 1:2 --node 1:3 -o out/

# Import a .fig into a modular .akd project and build it back
# (creating a split project also ensures <project>/.gitignore ignores .akort/)
akort-design import design.fig --split -o ./my-design --large-file
akort-design --root my-design build . -o rebuilt.fig --large-file

# Inspect what lies at a point of a rendered picture
akort-design inspect-at card.akd --node card --x 32 --y 24 --depth all --out insp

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
  fmt | lint | icons | render (export) | inspect-at | diff | watch | mcp | parity | vcs
```

### Fonts and Color Emoji

- **`--font-dir DIR`** (repeatable on `render`/`export`, `build`/`compile`, `check`, `lint`, `diff`, `watch`, `parity`, `mcp`, `inspect-at`): searches each directory recursively ahead of `OPENPENCIL_FONT_DIRS`, emitting `BuiltInFontReplaced` and `FontDirUnusable` diagnostics and scoping the compile cache key. In the Rust library API, set `DesignEngineConfig::font_dirs`.
- **`--emoji <auto|apple|noto|PATH>`** (on `render` PNG, `inspect-at`, `diff --visual`, `parity --engine rust`, `mcp`): selects the color emoji font (`auto` tries Apple Color Emoji, Noto Color Emoji, then other installed color fonts; `apple`, `noto`, or a font file path restrict rendering to that source only). Missing sources or glyphs emit `EmojiGlyphUnavailable` without silent fallback, and rendering with a non-Apple emoji font emits a once-per-run `EmojiFontNotFigma` diagnostic. Apple Color Emoji is proprietary and may not be redistributed; install or point to your own copy. In the Rust library API, set `DesignEngineConfig::emoji` or override per call via `RenderRequest::emoji`.

> **Breaking `.akdesign` syntax change in `v1.1.0`:** `line-height` now strictly requires an explicit unit (`24px`, `155%`, or `auto`). Unitless values (e.g. `line-height=24` or `line-height=1.55`) fail loudly at parse time with a fix hint; existing `v1.0.0` `.akdesign` files using bare pixel line-heights need `px` added.

## Display-List Cache

On a warm hit, `render` and `inspect-at` skip parsing, source/`.fig` decoding, layout, shaping, and display-list recording; they decode the cached display list and replay it directly.

- **Location & cap:** Entries live in `.akort/design-cache/dl/` beside the workspace—including beside a plain `.fig`, always inside the `JailedFs` root—with its own `.akort/design-cache/.gitignore` containing `*`. The directory is capped at `1 GiB` and trimmed oldest-first down to `768 MiB`; `.akort-tmp-*` files older than an hour are also removed.
- **When an entry is not used:** Any change to the source or project dependencies (compiled `.fig`, sidecar diagnostics, modules, listings, or files that appeared or disappeared), assets, theme file or overlay, fonts (including runtime `engine.shaper()` fonts and, when the list uses emoji, installed color emoji fonts), limits (`akdesign.toml`, effective `DesignLimits`, budget cap, or raised limits), or the running program (executable identity, compiler/format version, or `gpu` feature).
- **Status values (`list_cache`):** `off`, `stored`, `hit`, `rebuilt` (stale or corrupt entry replaced), and `unavailable` (rendered without the cache, with a `DisplayListCacheUnavailable` diagnostic). With the cache off, the status stays `off`; if the compiled `.fig` could not be kept in `.akort/design-cache`, a `CompiledFigCacheUnavailable` diagnostic says so. In the CLI, `DisplayListCacheStale` prints as `note:`; other cache diagnostics print as `warning:`.
- **Disabling & read-only folders:** Pass `--no-cache` to the CLI (disables only the display-list cache; `--direct` also bypasses the compiled `.fig` cache) or set `list_cache: ListCacheMode::Off` in `RenderRequest`. In a read-only workspace, an existing up-to-date entry can still hit; on a miss the picture and the limits are the same as in a writable one. The compiled `.fig` then goes to an unnamed file in the system's temporary folder, or to memory if that fails too, and the status is `unavailable` (`off` with `--no-cache`).
- **Never cached:** `--direct` (`render_direct`), repeated `--node` batch sessions, `diff`, `watch`, SVG export, caller-supplied budgets (`render_with_budget`), and frames limited by memory (neither stored nor reused).

Wall time of a whole `akort-design render` process, including its start and the PNG file (median of 3; Ryzen 9 7900X, RTX 4090, on a machine that was also running other work). *Cold* records and stores the entry, *warm* is a hit:

| Screen | `.fig` | Output | GPU cold | GPU warm | CPU cold | CPU warm |
|---|---:|---:|---:|---:|---:|---:|
| Material 3 `50723:10929` | `57.8 MB` | `352×580` | `1,361 ms` | `284 ms` | `1,507 ms` | `115 ms` |
| Umcode `1:2` | `1.0 MB` | `1720×1240` | `504 ms` | `518 ms` | `1,294 ms` | `1,042 ms` |
| Vesuvite `1:2` | `0.4 MB` | `1440×900` | `399 ms` | `390 ms` | `1,160 ms` | `1,017 ms` |
| DashStack `0:20272` (`2×`) | `16.7 MB` | `2880×2140` | `540 ms` | `563 ms` | `6,715 ms` | `6,466 ms` |

A hit saves the decoding and layout of the design, so it pays off for large files. Starting the GPU and drawing the pixels take as long as before; for the other three screens a GPU hit is no faster within the noise of the measurement.

## Profiling and Benchmarks

`render` (and `export`), `inspect-at`, `check`, and `build` (and `compile`) accept `--profile` and `--trace-out <path.json>`:

```bash
# Print the stage and paint-op waterfall (plus any GPU pass timings and notes on stderr)
akort-design render design.fig --profile -o screen.png

# Write a Chrome trace without printing the waterfall (open in ui.perfetto.dev)
akort-design render design.fig --trace-out trace.json -o screen.png

# Include the structured `profile` report in `--json` output (unchanged without `--profile`)
akort-design render design.fig --profile --json -o screen.png
```

- **`--profile`** prints a breakdown of wall time by stage (including `fig_encode`, `gpu_init_wait`, `file_write`, and an `unattributed` line for remaining wall time), paint op, GPU passes (when the adapter supports timestamp queries), counters, cache outcome (`hit`, `miss`, `bypass`, or `mixed`), and notes on stderr; with `--json`, it attaches the `profile` object to the JSON response.
- **`--trace-out <path.json>`** collects the same events and writes a Chrome Trace Event file for `ui.perfetto.dev` without printing the waterfall or altering `--json` output unless `--profile` is also passed; it refuses to overwrite the input or an output file.
- **Rust library API:** call `DesignEngine::set_profiling(true)` before rendering, inspecting, checking, or compiling, then retrieve the `ProfileReport` with `DesignEngine::take_last_profile()`.
- **Sampling profilers:** build with `cargo build --profile profiling --locked` (release optimizations with debug symbols) and run under `perf` or `samply`.
- **Repeatable benchmarks:** `scripts/bench.py` runs cold and warm cache measurements across GPU and CPU in isolated temporary copies and supports saving and diffing runs:

```bash
python3 scripts/bench.py --save before.json
python3 scripts/bench.py --compare before.json after.json
```

## Inspecting a Rendered Pixel (`inspect-at`)

```text
akort-design inspect-at <file> --x <f32> --y <f32> [--node ID] [--depth N|all] [--pad PX]
    [-s|--scale S] [--max-edge PX] [--backend <auto|cpu|gpu>] [--rounding <export|plugin>]
    [--blur-kernel <tent|gaussian>] [--dither <on|off>] [--png-compression <fast|compact>]
    [--mode M] [--theme FILE]
    [--set K=V] [--viewport WxH] [--no-cache] [-o|--out DIR] [--json]
```

Running against `card.akd` (a `240×100` `Card` artboard containing `text "Ready" id="card.title"`):

```console
$ akort-design inspect-at card.akd --node card --x 32 --y 24 --depth all --backend cpu --out insp
pixel (32, 24) point (32, 24) #dbdee2ff | 240x100 @1x | backend cpu | cache stored
context: insp/context.png (49x49 at 8,0)
[0] Text "Ready" id=card.title occ=card/card.title
  source: card.akd:3:5
  world: [16, 16, 71, 38]  local: [0, 0, 55, 22]
  opacity: 1  blend: PassThrough
  fills: #f8fafcff
  text: "Ready" | Inter Semi Bold w600 18px lh=auto ls=0px align=Left/Top color=#f8fafcff
  ancestors: Canvas "Page 1" > Frame "Card"
  element: insp/element_0.png (53x18 at 17,20)
[1] Frame "Card" id=card
  source: card.akd:2:3
  world: [0, 0, 240, 100]  local: [0, 0, 240, 100]
  opacity: 1  blend: PassThrough
  fills: #0f172aff
  ancestors: Canvas "Page 1"
  element: insp/element_1.png (240x100 at 0,0)
```

- **What counts as a hit:** Each pixel uses 16 fixed samples (2×2 texels × 4 pass samples). A node hits when one of its own draw commands, painted opaque (or a text or icon box), covers a sample also covered by every enclosing clip and mask. Mask layers themselves never hit (they appear in `clips`), closed-form blurred rectangles and inlined children hit via their sharp outline, and hidden or opacity-0 nodes never hit. Hits are ordered front to back. In extreme cases a clip, mask or stroke cannot be checked exactly, such as an effect wider than the largest surface or a backdrop-reading mask inside a blurred layer. The node is then listed by what is certain, and an `InspectHitUnproven` diagnostic names it and says why.
- **What an element picture shows:** `element_<idx>.png` draws the node and its subtree at the same transform, scale, and canvas grid, with its own opacity, layer, and effects and its ancestors' clips and masks, but without ancestor opacity, blend modes, or effects. Background blurs and glass see nothing behind. The PNG is cropped to its non-transparent bounds (`origin_px`). An inlined child of a bare blurred frame gets `element: None` with `InspectElementUnavailable`, and at most 64 element pictures are rendered per call (`InspectPicturesLimited`).
- **Rust API:** `DesignEngine::inspect_at(file, node_id, &InspectRequest)` returns `InspectReport` with `pixel`, `rgba`, `hits: Vec<InspectHit>`, `has_more`, `context: InspectPicture`, `list_cache`, and `diagnostics` (re-exported in `akort_design::prelude`).

## Editing Designs

Typed edits are represented by `EditOp` (`MoveNode`, `ResizeNode`, `SetFill`, `SetOpacity`, `SetText`, `SetOverride`, `SetToken`):

- **`patch_source(source, file, ops, limits)`** rewrites only the edited value byte ranges and re-parses after each operation to prove the document matches `apply_to_document`. One edit moves text: a `$token` for the second or a later fill in a node's header takes that fill out of the header and writes it as `fill $token` at the front of the node's body (which is created if there is none), because a token in the header also binds the first fill.
- **`DesignEngine::apply_edits(file, ops)`** resolves each node or token to its module, patches all affected modules, re-links the whole project through `TracedFs`, and commits atomically only if nothing observed changed before the exclusive lock. An edit is refused as `BreaksProject` if a token alias it writes fails in any combination of modes (a cycle, a missing token, another type), or if that takes more than 100,000 steps to check; a failure that was there before does not block edits elsewhere. Returns `EditOutcome::Committed(CommitReport)` or `EditOutcome::Refused { op, reason }`.
- **Refusals (`EditRefusal`):** `NodeNotFound`, `TokenNotFound`, `InvalidValue`, `PlacedByMatrix`, `SizedByLayout`, `NoSolidFill`, `TextHasSpans`, `BoundToToken`, `SeveralDeclarations`, `BreaksProject`, and `CommentInsideValue`.
- **Live display-list patching (`patch_display_list` → `LivePatch`):** Intentionally narrow today—anything unproven returns `LivePatch::NeedsFullRebuild(RebuildReason)`. Only `MoveNode`, `SetOpacity`, and `SetFill` with `FillValue::Color` are ever applied; `ResizeNode`, `SetText`, `SetOverride`, `SetToken`, and `FillValue::Token` always rebuild. The scene must have a single root `Frame` with no underlay, progressive blur, glass, noise, texture, layer blur, pattern paint, or closed-form blur; the target must be a single non-inlined, non-mask occurrence outside masks and instances with no visible effects.
  - `MoveNode` additionally requires a clipped root frame, no viewport, fixed/unbound square-cornered opacity-1 `Frame` ancestors without auto layout, `Min` constraints, no matrix/rotation/flip/size binding, no stored geometry, a subtree of plain rects/rounded rects/ellipses/non-round-clipped frames with solid fills and no strokes, and exact `1/256`-grid translations below `32,768`.
  - `SetOpacity` and `SetFill` also work under an open root. `SetOpacity` requires an unbound opacity with both old and new values in `(0, 1 - 1e-4)`. `SetFill` requires a plain rect/rounded rect/ellipse/frame with no shared fill style, no visible strokes, no token binding, exactly one visible fill matching `index`, and the same alpha.

## Release Notes (`v1.2.0`)

- **Breaking change for library users:** `RenderRequest` and `RenderResult` have a new public field `list_cache` (`ListCacheMode` and `ListCacheStatus`); `RenderRequest` also has `emoji`, `DesignEngineConfig` has `font_dirs` and `emoji`, and `RasterOptions` has `emoji` and `font_dirs`. Existing struct literals of these three must name the new fields or end in `..Default::default()`, and `RenderResult` struct literals must provide an explicit `list_cache: ListCacheStatus::...` field.
- **Added:** Persistent display-list cache (`.akort/design-cache/dl/`, `render --no-cache`, `list_cache` status reporting); `inspect-at` CLI command and `DesignEngine::inspect_at` API; typed source edits (`EditOp`, `patch_source`, `DesignEngine::apply_edits`) and narrow live display-list patching (`patch_display_list`, `LivePatch`); `--font-dir` and `--emoji`.
- **Rendering:** Noise and Texture are drawn, glass works on any outline, and strokes, progressive blurs, and image or gradient shadows are closer to Figma, so pictures of designs with these effects change. The cache key covers the emoji source, the font directories, and the fonts themselves.
- **Source files are `.akd` now:** `import` and `sync-back` write `.akd` files (`pages/home.akd`, `card.akd.fig-envelope.json`), while `.akdesign` files are read as before and may be mixed with them. `import --out card.akdesign` still writes that name. `card.akd` and `card.akdesign` in one directory, or their two envelopes, are an error. The manifest stays `akdesign.toml`. Run `akort-design vcs install-git-drivers` again so that Git also uses the drivers for `*.akd`.
- **Changed:** Creating a split project (`import --split` writing a first `akdesign.toml`) now creates `<design-root>/.gitignore` with `.akort/`, or appends `.akort/` while preserving existing bytes intact. Existing rules are read with Git's glob rules: a file that already ignores `.akort/` stays as it is, and so does one whose last matching rule re-includes it with `!`, which is reported as `ProjectGitignoreNotUpdated`. `DisplayListCacheStale` prints as `note:` in the CLI. The root `.gitignore` no longer counts against the file and size limits of a project. Files that a commit replaces keep their permissions. A valid `.akd` now also renders where `.akort/design-cache` cannot be written; v1.1.0 failed there.

## Engineering & Security Guarantees

- **Pure Rust & safe:** `[lints.rust] unsafe_code = "forbid"` across the crate; zero `*-sys` C/native bindings.
- **Typed IR & bounded files:** Zero `serde_json::Value` in `src/`; every Rust source file kept under `1,000` lines; explicit memory, node, surface, and image-dimension budgets.
- **Workspace jail:** Root-scoped `JailedFs` (`rustix` `openat` + `O_NOFOLLOW` on Unix; fail-closed where unsupported).
- **WASM target:** Library compiles cleanly for `wasm32-unknown-unknown` (`--no-default-features --features wasm`).
- **No silent fallbacks:** Missing assets, clamped bounds, downgraded quality, and unrendered features emit structured diagnostics.

## Toolchain

- Rust `edition = "2024"`, MSRV `1.100.1` (pinned in `rust-toolchain.toml` and `Cargo.toml`).

## Repository Layout

- `src/ir/`, `src/lang/`, `src/linker/`, `src/split_io/` — Typed IR, `.akd` parser/formatter, project linker, and modular project I/O.
- `src/kiwi/` — Lossless Figma Kiwi binary schema decoder/encoder and `.fig` archive compiler.
- `src/layout/`, `src/scene/`, `src/text_icons/`, `src/variables/` — Taffy layout engine, scene graph & component instance resolution, Cosmic Text shaping & bundled Lucide icons, and multi-mode variables.
- `src/raster/` — Shared `DisplayList`, exact Figma color/blur/glass/stroke math (`src/raster/exact/`), `wgpu`/WGSL GPU backend (`src/raster/gpu/`), pure-Rust CPU backend (`src/raster/cpu/`), and SVG exporter.
- `src/engine/`, `src/lint/`, `src/parity/`, `src/vcs/`, `src/mcp/`, `src/bin/` — High-level engine API, design linter, parity harness, Git drivers, MCP server, and CLI binary.
- `assets/` — Bundled fonts (`Inter`, `JetBrainsMono`), 105 Lucide SVG icons, and canonical Kiwi schema (`assets/kiwi/fig.kiwi.bin`).
- `examples/` — Runnable Rust library examples (`inspect_design`, `compile_and_render`, `lint_and_diff`).
- `packaging/`, `scripts/`, `flake.nix` — Distribution manifests, shell installer (`packaging/install.sh`), manifest sync tool (`scripts/update-packaging.py`), Nix flake, and maintainer guide ([packaging/README.md](packaging/README.md)).

## License

Licensed under the [MIT License](LICENSE). Third-party attributions and font/icon licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
