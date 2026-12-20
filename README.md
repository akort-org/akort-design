# akort-design

Standalone pure-Rust headless UI design engine, compiler, linter, VCS toolkit, and read-only Figma-compatible MCP server.

## Overview

- **`.akdesign` native format:** Strictly design-only, pure static declarative brace-block syntax (zero scripting engines, zero expressions, zero control flow) with semantic dot-kebab IDs, design tokens, multi-mode theme overrides, and Code Connect mappings.
- **`.fig` compiled artifact:** Deterministic Kiwi binary ZIP archives compiled from `.akdesign` files or modular `akdesign.toml` projects via pure-Rust compression (`flate2` `rust_backend` + `ruzstd` read support).
- **Modular project layout:** Enforces acyclic folder-DAG rules (`tokens/`, `themes/`, `components/`, `screens/`, `pages/`, `preservation/`, `assets/`) inside a root-scoped `rustix` `openat` + `O_NOFOLLOW` jail on Unix (fail-closed on platforms without handle-relative jail support).
- **Read-only Figma MCP (`akort-design mcp`):** Exposes 6 stdio JSON-RPC 2.0 inspection, rendering, and verification tools (`get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, `verify_design`) within a strict `<= 900` token schema budget.
- **Pure-Rust & safe:** First-party targets forbid `unsafe_code` (`[lints.rust] unsafe_code = "forbid"`), with zero `*-sys` C/native crates.

## Toolchain

- Rust `edition = "2024"`, MSRV `1.100.1` (pinned in `rust-toolchain.toml` and `Cargo.toml`).

## Repository Layout

- `assets/fonts/` — Bundled `Inter-Regular.ttf` and `JetBrainsMono-Regular.ttf` with SIL OFL 1.1 texts.
- `assets/icons/` — 105 bundled Lucide SVG icons with `Lucide-LICENSE.txt`.
- `assets/kiwi/fig.kiwi.bin` — Embedded canonical Figma Kiwi binary schema chunk.
- `tests/fixtures/` — Minimal `.akdesign` and OpenPencil golden `.fig` fixtures.

## License

Licensed under the [MIT License](LICENSE). Third-party attributions and font/icon licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
