---
name: akort-design
description: >-
  Work with `akort-design`, the standalone pure-Rust UI design engine: the `.akd` design language
  (older alias `.akdesign`), lossless `.fig` import and export, PNG/SVG rendering on GPU or CPU,
  pixel inspection, linter, Git merge drivers and a read-only MCP server. Use whenever authoring,
  importing, building, rendering, inspecting, diffing, linting or merging `.akd`, `.akdesign` or
  `.fig` design files, or extracting tokens or components from them.
---

# akort-design (v1.3.0)

A headless design engine. `.akd` text files are the source; `.fig`, PNG and SVG are built from them.

**Never read `akort-design`'s Rust source tree (`src/`) when authoring `.akd` — use `akort-design docs <topic>` or `akort-design docs --search <term>` instead.** The documentation is built into the program and matches its version.

## 1. Read the docs this way

1. Start with the cheat sheet and the list of topics. It is short and often enough:

   ```bash
   akort-design docs
   ```

2. If you need more, name all the topics you need in **one** call:

   ```bash
   akort-design docs layout effects
   ```

3. For a single question, search:

   ```bash
   akort-design docs --search "line-height"
   ```

Topics: `quickstart`, `header`, `nodes`, `layout`, `typography`, `paints`, `strokes`, `effects`, `tokens`, `components`, `exports`, `cli`, `patterns`, `troubleshooting`. Aliases such as `text`, `fills` or `radius` work, and a command name such as `render` gives the flags of that command.

Do not ask for `all` or `language` unless you really need the whole text; they are long.

Over MCP, the same is `get_authoring_docs`: `{}`, `{"topics": ["layout", "effects"]}` or `{"query": "line-height"}`.

## 2. Author a design

```akd
design "Status Card" version=1 {
  tokens "Theme" modes=[dark, light] {
    color bg.surface = #0f172a light=#ffffff
    color text.main  = #f8fafc light=#0f172a
  }

  artboard "Card" id="card" w=240 h=100 fill=$bg.surface layout=column p=16 gap=8 {
    text "Ready" id="card.title" font="Inter" weight=600 size=18 color=$text.main
    text "All checks passed" id="card.note" font="Inter" size=12 line-height=16px color=$text.main
  }
}
```

The loop:

```bash
akort-design check card.akd                      # after every edit
akort-design render card.akd --node card -o card.png
akort-design fmt card.akd                        # when done
```

Then **look at the picture**, and read the warnings of `render`: unknown icons and missing fonts appear only there, not in `check`.

Mistakes made most often:

- `line-height` needs a unit: `24px`, `150%` or `auto`.
- Every node needs a unique `id` in lower case, like `card.title`.
- Icons: only the bundled names. Search with `akort-design icons <part of name>`.
- Padding on all sides is `p=16`; `padding` takes a list.
- Comments start with `//`.
- Names like `Rectangle 1` and low text contrast fail `check`.

For an error you do not understand: `akort-design docs --search "<words of the message>"`.

## 3. Render and inspect

```bash
akort-design render app.fig --node 31:66 -s 2 -o out.png          # a .fig needs no import
akort-design render app.fig --node 1:2 --node 1:3 -o out/         # many nodes, one load
akort-design render card.akd --all-modes -o modes/                # one picture per mode
akort-design inspect-at card.akd --node card --x 32 --y 24 --depth all --out insp
```

- The renderer uses the GPU (wgpu) and falls back to the CPU with a warning. `--backend cpu` or `gpu` forces one.
- `inspect-at` answers "what is drawn here?": nodes front to back with source line, box, fills, text and tokens. Use it instead of guessing when a picture looks wrong.
- Repeated renders are faster through the display-list cache in `.akort/design-cache/dl/`. It notices changes by itself. `--no-cache` skips it; `--direct` also skips the compiled `.fig`.
- Fonts: Inter and JetBrains Mono are built in. For any other, also one installed on the system, give `--font-dir DIR`. Emoji font: `--emoji auto|apple|noto|PATH`.

## 4. Work with `.fig` files and projects

```bash
akort-design import app.fig -o app.akd                 # one file and its .fig-envelope.json
akort-design import app.fig --split -o ws/             # project: akdesign.toml, tokens/, components/, screens/, pages/
akort-design --root ws build . -o out.fig              # whole project
akort-design --root ws sync-back updated.fig           # changes from Figma; the .fig must lie in ws/
akort-design --root ws extract card.title --to components/title.akd --name Title
```

- Keep the envelope file: it holds the original data of nodes you do not touch.
- `.akd` is the extension to write. `.akdesign` files are read as before, but `x.akd` and `x.akdesign` side by side are an error.
- In a project, paths and `use` lines start at the root. Pass `--root`, or run in the project folder.

## 5. Other commands

```bash
akort-design lint card.akd --fix                       # safe automatic fixes
akort-design tokens card.akd -f css -o tokens.css      # json, css, tailwind, dtcg, gpui
akort-design diff old.akd new.akd --visual -f markdown
akort-design watch card.akd                            # recompile on change; shows errors and goes on
akort-design parity parity.toml                        # compare with reference PNGs
akort-design --root . vcs install-git-drivers          # Git diff and merge; repeat it in repositories set up before .akd
```

Flags of a command: `akort-design docs render`, or `docs cli` for all of them.

## 6. MCP server

```bash
akort-design --root ws mcp
```

Read-only, over stdin and stdout, confined to the root. Tools: `get_authoring_docs`, `get_metadata`, `get_design_context`, `get_variable_defs`, `get_screenshot`, `get_code_connect_map`, `verify_design`. Parameters: the tool list itself, or `akort-design docs --search verify_design`.

There is no editing tool. Change the `.akd` text, then run `check`.

## 7. Scripts and limits

- Add `--json` when you parse the output. Errors are then `{"error":{"code","message"}}` on stderr.
- Exit codes: 0 success, 1 invalid design or failed check, 2 wrong flags, 3 syntax or imports, 4 not found or outside the root, 5 too large, 6 interrupted write (`vcs recover`), 7 unsupported, 8 rendering, 9 system.
- `diff` exits with 0 even if the designs differ; read its output.
- Over 5,000 nodes: add `--large-file`, or set `profile = "large_file"` under `[limits]` in `akdesign.toml`.
- Files outside the root and symbolic links are refused. Set `--root` to the folder of the file.
- `vcs merge base ours theirs` overwrites `ours` unless you give `-o`.

## 8. Changing akort-design itself

Only modifying the engine itself requires reading the Rust repository source. Follow the repository's hardening rules, and build with `forge`, not `cargo`.
