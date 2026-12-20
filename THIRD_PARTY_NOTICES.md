# Third-Party Notices

`akort-design` is licensed under the MIT License (see [LICENSE](LICENSE)). This file documents third-party software, schemas, fonts, and icons bundled with or used by `akort-design`.

---

## Bundled Fonts

### Inter (`assets/fonts/Inter-Regular.ttf`)
- **Copyright:** Copyright 2016 The Inter Project Authors (https://github.com/rsms/inter)
- **Reserved Font Name:** `Inter`
- **License:** SIL Open Font License, Version 1.1
- **Full license text:** [assets/fonts/OFL-Inter.txt](assets/fonts/OFL-Inter.txt)

### JetBrains Mono (`assets/fonts/JetBrainsMono-Regular.ttf`)
- **Copyright:** Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)
- **Reserved Font Name:** `JetBrains Mono`
- **License:** SIL Open Font License, Version 1.1
- **Full license text:** [assets/fonts/OFL-JetBrainsMono.txt](assets/fonts/OFL-JetBrainsMono.txt)

---

## Bundled Icons

### Lucide Icons & Feather (`assets/icons/*.svg`, 105 SVG files)
- **Copyright:** Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2026 as part of Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2026.
- **License:** ISC License (Lucide) / MIT License (portions derived from Feather)
- **Full license text:** [assets/icons/Lucide-LICENSE.txt](assets/icons/Lucide-LICENSE.txt)

---

## Bundled Schema & Reference Tooling

### Kiwi Schema Format & Runtime (`assets/kiwi/fig.kiwi.bin`)
- **Origin:** Adapted from Evan Wallace's Kiwi schema format (`https://github.com/evanw/kiwi`) via `@open-pencil/kiwi` v0.18.0.
- **Copyright:** Copyright (c) 2016-2023 Evan Wallace
- **License:** MIT License

```text
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### OpenPencil (`@open-pencil/*` v0.18.0)
- **Origin:** `https://github.com/open-pencil/open-pencil` — used for `.kiwi` binary schema extraction and golden `.fig` fixture generation / parity oracle verification.
- **Copyright:** Copyright (c) 2026 Danila Poyarkov and OpenPencil contributors
- **License:** MIT License

---

## Pure-Rust Core Dependencies

### `tiny-skia` / `tiny-skia-path`
- **Copyright:** Copyright (c) Yevhenii Reizner and contributors
- **License:** **BSD-3-Clause**

### `taffy`
- **Copyright:** Copyright (c) Visly / Taffy Authors
- **License:** MIT License

### Additional Pure-Rust Dependencies
Declared in `Cargo.toml` (exact resolved versions and licenses are locked in `Cargo.lock` once generated):

| Crate | Typical License |
| --- | --- |
| `resvg`, `usvg`, `roxmltree`, `svgtypes` | MPL-2.0 |
| `kurbo` | Apache-2.0 OR MIT |
| `cosmic-text` | MIT OR Apache-2.0 |
| `image`, `png` | MIT OR Apache-2.0 |
| `flate2` (`rust_backend`), `crc32fast`, `ruzstd` | MIT OR Apache-2.0 |
| `rustix` (Unix target) | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `serde`, `serde_json`, `toml`, `quick-xml`, `thiserror`, `regex`, `sha2`, `hex`, `base64` | MIT OR Apache-2.0 |
| `tempfile` (dev-dependency) | MIT OR Apache-2.0 |
