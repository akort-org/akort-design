# akort-design

Standalone pure-Rust headless UI design engine, `.akdesign` DSL compiler, lossless binary `.fig` importer/exporter, deterministic GPU (`wgpu`/WGSL) and CPU rasterizer + SVG renderer, linter, visual/structural diff engine, Git VCS toolkit, and read-only Figma-compatible MCP server.

## Figma Render Parity (`v1.0.0`)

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
- **Remaining `12,465` pixels:** Roughly half come from Figma-side GPU/float artifacts (including un-cleared GPU scratch-texture leaks on outer shadow rows, `r=3` lattice blur ties, and `f32` Loop-Blinn cubic cancellation on DashStack), with the remainder split across round-clip glass outer edges, two focused Material 3 chips, and scattered single-pixel AA/corner bytes.

### Newer Figma Effects (`v1.0.0`)

All newer Figma effect payloads survive `.fig ↔ .akdesign` import and compilation losslessly. Every unsupported or approximate case emits an explicit structured diagnostic (no silent fallbacks):

- **Rendered:** Liquid Glass (rounded rectangles), variable-width strokes (straight lines, curves, closed paths, inside alignment), progressive blur (upright layers), and wavering/dynamic strokes (`mt19937` PRNG seeded from `strokeSeed`).
- **Preserved with warning (not yet rendered):** Noise and Texture effects stay switched off in `v1.0.0` (awaiting full seed-derivation rules) and emit explicit diagnostics when encountered; glass on ellipses/stars, rotated progressive blurs, round caps on thinning variable-width strokes, and very fine wavering steps also emit explicit warnings.

### Lossless `.fig ↔ .akdesign` Round-Tripping

Under `--large-file` (`100,000` nodes / `256 MB`), **5 of 6** full real-world kits round-trip `.fig → .akdesign → .fig` with identical nodes: Material 3 (`91,485` nodes), DashStack (`40,920`), Umcode (`10,765`), SDS (`9,676`), and Vesuvite (`2,915`). IBM Carbon v11 (`187,757` nodes) exceeds the `100,000`-node cap.

## Capabilities

- **`.akdesign` native format:** Static, design-only declarative syntax (zero scripting, expressions, or control flow) with semantic IDs, design tokens, multi-mode theme overlays, and Code Connect mappings.
- **`.fig` Kiwi binary codec:** Deterministic pure-Rust reader and writer (`flate2` `rust_backend` + `ruzstd`, SHA-1 image asset hashing) that opens directly in Figma.
- **Unified DisplayList + GPU / CPU / SVG renderers:** Single `DisplayList` recorded once and replayed across `wgpu`/WGSL GPU (`67M px` per-image cap), pure-Rust CPU (`33.5M px` cap), and SVG backends. Supports `--rounding <export|plugin>` (Figma desktop Export vs plugin `exportAsync`), `--blur-kernel <tent|gaussian>`, and `--dither <on|off>`.
- **Modular project layout:** Enforces acyclic folder-DAG rules (`tokens/`, `themes/`, `components/`, `screens/`, `pages/`, `preservation/`, `assets/`) inside a root-scoped `JailedFs` workspace jail.
- **Read-only Figma MCP (`akort-design mcp`):** Stdio JSON-RPC 2.0 server exposing `get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, and `verify_design`.
- **Git VCS toolkit (`akort-design vcs`):** Semantic `textconv`, three-way structural merge driver, recovery tools, and `install-git-drivers`.

## Quick Start

```bash
# Build (Rust edition 2024, MSRV 1.100.1)
cargo build --release --locked

# Render a .fig or .akdesign node to PNG (GPU with automatic CPU fallback)
akort-design render design.fig --node 1:2 --scale 2 --backend auto -o screen.png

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
  fmt | lint | render (export) | diff | watch | mcp | parity | vcs
```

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

## License

Licensed under the [MIT License](LICENSE). Third-party attributions and font/icon licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
