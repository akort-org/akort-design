# akort-design

Standalone pure-Rust headless UI design engine, compiler, linter, VCS toolkit, and read-only Figma-compatible MCP server.

## Current Status (Seam 0)

Seam 0 ships the frozen foundation only:
- **Frozen IR (`src/ir/`):** Design document, node, style, token, and diagnostic schemas.
- **Trait contracts & limits (`src/traits.rs`, `src/limits.rs`, `src/error.rs`):** Shared boundaries and bounded resource limits.
- **Workspace jail (`src/fs.rs`):** Root-scoped `JailedFs` using `rustix` `openat` + `O_NOFOLLOW` on Unix (fail-closed on platforms without handle-relative jail support).
- **Embedded assets & fixtures (`assets/`, `tests/fixtures/`):** Bundled fonts (`Inter-Regular.ttf`, `JetBrainsMono-Regular.ttf`), 105 Lucide SVG icons, canonical Kiwi binary schema (`assets/kiwi/fig.kiwi.bin`), and minimal `.akdesign` / OpenPencil golden `.fig` fixtures.

The CLI binary (`src/bin/akort_design.rs`) is currently a Seam 0 entrypoint stub; the full engine modules and CLI/MCP subcommands are planned capabilities being wired in Waves 1–2.

## Planned Architecture (Waves 1–2)

- **`.akdesign` native format:** Strictly design-only, pure static declarative brace-block syntax (zero scripting engines, zero expressions, zero control flow) with semantic dot-kebab IDs, design tokens, multi-mode theme overrides, and Code Connect mappings.
- **`.fig` compiled artifact:** Deterministic Kiwi binary ZIP archives compiled from `.akdesign` files or modular `akdesign.toml` projects via pure-Rust compression (`flate2` `rust_backend` + `ruzstd` read support).
- **Modular project layout:** Enforces acyclic folder-DAG rules (`tokens/`, `themes/`, `components/`, `screens/`, `pages/`, `preservation/`, `assets/`) inside `JailedFs`.
- **Read-only Figma MCP (`akort-design mcp`):** Planned stdio JSON-RPC 2.0 server exposing 6 inspection, rendering, and verification tools (`get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, `verify_design`) within a strict `<= 900` token schema budget.
- **Pure-Rust & safe:** First-party targets forbid `unsafe_code` (`[lints.rust] unsafe_code = "forbid"`), with zero `*-sys` C/native crates.

## Toolchain

- Rust `edition = "2024"`, MSRV `1.100.1` (pinned in `rust-toolchain.toml` and `Cargo.toml`).

## Repository Layout

- `src/ir/`, `src/error.rs`, `src/limits.rs`, `src/traits.rs`, `src/fs.rs`, `src/fixtures.rs` — Seam 0 frozen contracts, `JailedFs`, and fixture helpers.
- `src/bin/akort_design.rs` — Seam 0 CLI entrypoint stub (wired in Wave 2B, `lane-cli-e2e`).
- `assets/fonts/` — Bundled `Inter-Regular.ttf` and `JetBrainsMono-Regular.ttf` with verbatim SIL OFL 1.1 texts.
- `assets/icons/` — 105 bundled Lucide SVG icons with verbatim `Lucide-LICENSE.txt`.
- `assets/kiwi/fig.kiwi.bin` — Embedded canonical Figma Kiwi binary schema chunk.
- `tests/fixtures/` — Minimal `.akdesign` and OpenPencil golden `.fig` fixtures.
- `tests/seam_contracts_tests.rs` — Seam 0 contract and limit tests.

## License

Licensed under the [MIT License](LICENSE). Third-party attributions and font/icon licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
