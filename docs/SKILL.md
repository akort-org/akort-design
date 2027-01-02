---
name: akort-design
description: >-
  Work with `akort-design`, the standalone pure-Rust UI design engine: the `.akd` design language
  (older alias `.akdesign`), lossless `.fig` import and export, PNG/SVG rendering on GPU or CPU,
  pixel inspection, linter, Git merge drivers and a read-only MCP server. Use whenever authoring,
  importing, building, rendering, inspecting, diffing, linting or merging `.akd`, `.akdesign` or
  `.fig` design files, or extracting tokens or components from them.
---

# akort-design (v1.5.1)

A headless design engine. You write `.akd` text files; `akort-design` builds `.fig`, PNG, and SVG files from them.

**Never read `akort-design`'s Rust source tree (`src/`) when authoring `.akd`. Use `akort-design docs <topic>` or `akort-design docs --search <term>` instead.** The documentation is built into the binary and always matches its version.

## 1. Find what you need in the docs

1. Start with the cheat sheet and topic list. It's short and often all you need:

   ```bash
   akort-design docs
   ```

2. For more detail, request every topic you need in **one** call:

   ```bash
   akort-design docs layout effects
   ```

3. To answer a specific question, search:

   ```bash
   akort-design docs --search "line-height"
   ```

Topics: `quickstart`, `header`, `nodes`, `layout`, `typography`, `paints`, `strokes`, `effects`, `tokens`, `components`, `exports`, `cli`, `patterns`, `troubleshooting`. Aliases such as `text`, `fills`, and `radius` also work, and a command name such as `render` shows that command's flags.

Avoid `all` and `language` unless you really need the full text; both are long.

The MCP equivalent is `get_authoring_docs`: `{}`, `{"topics": ["layout", "effects"]}`, or `{"query": "line-height"}`.

## 2. Author a design

```akd
design "Status Card" version=1 {
  tokens "Theme" modes=[dark, light] {
    color bg.surface = #0f172a light=#ffffff
    color text.main  = #f8fafc light=#0f172a
  }

  artboard "Card" id="card" w=240 h=100 fill=$bg.surface
      layout=column p=16 gap=8 {
    text "Ready" id="card.title"
        font="Inter" weight=600 size=18 color=$text.main
    text "All checks passed" id="card.note"
        font="Inter" size=12 line-height=16px color=$text.main
  }
}
```

The edit loop:

```bash
akort-design check card.akd                      # after every edit
akort-design render card.akd --node card -o card.png
akort-design fmt card.akd                        # when done
```

Then **look at the rendered image** and read any warnings from `render`. Missing fonts are reported only there, not by `check`.

Common mistakes:

- `line-height` needs a unit: `24px`, `150%`, or `auto`.
- Every node needs a unique, lowercase `id`, such as `card.title`.
- Only bundled icons are available. Search for names with `akort-design icons <part of name>`.
- Use `p=16` for equal padding on all sides; `padding` takes a list.
- Don't copy nodes or paints. States are variants, content is overrides, and a shared gradient or border is a `paint` style: `akort-design docs --search reuse`.
- Comments start with `//`.
- Placeholder names such as `Rectangle 1` and low text contrast fail `check`.

If an error isn't clear, search for its wording: `akort-design docs --search "<words from the message>"`.

## 3. Render and inspect

```bash
# Render a .fig directly, without importing it
akort-design render app.fig --node 31:66 -s 2 -o out.png
# Render several nodes while loading the file once
akort-design render app.fig --node 1:2 --node 1:3 -o out/
# Render one image per mode
akort-design render card.akd --all-modes -o modes/
# List every node at a point and save image crops
akort-design inspect-at card.akd --node card --x 32 --y 24 --depth all -o insp
```

- Rendering uses the GPU (wgpu) and falls back to the CPU with a warning. Force one with `--backend gpu` or `--backend cpu`.
- `inspect-at` tells you what was drawn at a pixel. It lists nodes front to back with their source line, bounds, fills, text, and tokens. When a render looks wrong, use it instead of guessing.
- PNGs are encoded for speed by default. Add `--png-compression compact` for smaller files with identical pixels.
- To see where the time goes, add `--profile`, or `--trace-out trace.json` for a Perfetto trace.
- Repeated renders reuse the display-list cache in `.akort/design-cache/dl/`, which updates itself when inputs change. `--no-cache` skips it; `--direct` also skips the compiled `.fig`.
- Inter and JetBrains Mono are built in. For any other font, including fonts installed on your system, pass `--font-dir DIR`. Choose an emoji font with `--emoji auto|apple|noto|PATH`.

## 4. Work with `.fig` files and projects

```bash
# Import into one file, plus its .fig-envelope.json
akort-design import app.fig -o app.akd
# Import as a project: akdesign.toml, tokens/, components/, screens/, pages/
akort-design import app.fig --split -o ws/
# Build the whole project
akort-design --root ws build . -o out.fig
# Merge changes made in Figma; updated.fig must be inside ws/
akort-design --root ws sync-back updated.fig
# Move a node into its own component file
akort-design --root ws extract card.title --to components/title.akd --name Title
```

- Keep the envelope file. It holds the original data for nodes you haven't edited.
- Use `.akd` for new files. `.akdesign` files still work, but having both `x.akd` and `x.akdesign` in one directory is an error.
- In a project, file paths and `use` paths are relative to the root. Pass `--root`, or run commands from the project directory.

## 5. Other commands

```bash
akort-design lint card.akd --fix                   # apply safe fixes
akort-design tokens card.akd -f css -o tokens.css  # or json, tailwind, dtcg, gpui
akort-design diff old.akd new.akd --visual -f markdown
akort-design watch card.akd                        # recompile on every change
akort-design parity parity.toml                    # compare with reference PNGs
akort-design --root . vcs install-git-drivers      # Git diff and merge support
```

`watch` reports compile errors and keeps running. Rerun `install-git-drivers` in any repository set up before `.akd` was introduced.

For a command's flags, run `akort-design docs render` (or any other command name). `akort-design docs cli` covers them all.

## 6. MCP server

```bash
akort-design --root ws mcp
```

The server is read-only, communicates over stdin and stdout, and can't access files outside the root. Tools: `get_authoring_docs`, `get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, `verify_design`. For parameters, see the tool list itself or run `akort-design docs --search verify_design`.

There is no editing tool. Edit the `.akd` file, then run `check`.

## 7. Scripts and limits

- Add `--json` when parsing output. Errors are then written to stderr as `{"error":{"code","message"}}`.
- Exit codes: 0 success, 1 invalid design or failed check, 2 invalid flags, 3 syntax or import error, 4 not found or outside the root, 5 limit exceeded, 6 interrupted write (run `vcs recover`), 7 unsupported, 8 rendering error, 9 system error.
- `diff` exits with 0 even when the designs differ, so read its output.
- For designs over 5,000 nodes, add `--large-file` or set `profile = "large_file"` under `[limits]` in `akdesign.toml`.
- Symbolic links and files outside the root are rejected. Set `--root` to the directory that contains the file.
- `vcs merge base ours theirs` overwrites `ours` unless you pass `-o`.

## 8. Changing akort-design itself

Read the Rust source only when you are changing the engine itself. Follow the repository's hardening rules, and build with plain `cargo`, not `forge`. `cargo` runs through `mbx` on this machine: one shared place for all build folders (`target` in a worktree is a link into it), one cache, clean-up by itself. So never set `CARGO_TARGET_DIR`, and run `mbx clean` in a worktree you are done with.
