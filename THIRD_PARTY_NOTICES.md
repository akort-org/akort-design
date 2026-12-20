# Third-Party Notices

`akort-design` is licensed under the MIT License (see [LICENSE](LICENSE)). This file documents third-party software, schemas, fonts, and icons bundled with or used by `akort-design`, including verbatim upstream license texts.

---

## Bundled Fonts

### Inter (`assets/fonts/Inter-Regular.ttf`)
- **Upstream source:** `https://raw.githubusercontent.com/rsms/inter/master/LICENSE.txt`
- **Copyright:** `Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)`
- **Reserved Font Name:** None specified in upstream `LICENSE.txt`
- **License:** SIL Open Font License, Version 1.1
- **Full verbatim license text:** [assets/fonts/OFL-Inter.txt](assets/fonts/OFL-Inter.txt)

### JetBrains Mono (`assets/fonts/JetBrainsMono-Regular.ttf`)
- **Upstream source:** `https://raw.githubusercontent.com/JetBrains/JetBrainsMono/master/OFL.txt`
- **Copyright:** `Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)`
- **Reserved Font Name:** None specified in upstream `OFL.txt` (verified across `master`, `v2.304`, and `v2.210`)
- **License:** SIL Open Font License, Version 1.1
- **Full verbatim license text:** [assets/fonts/OFL-JetBrainsMono.txt](assets/fonts/OFL-JetBrainsMono.txt)

---

## Bundled Icons

### Lucide Icons & Feather (`assets/icons/*.svg`, 105 SVG files)
- **Upstream source:** `https://raw.githubusercontent.com/lucide-icons/lucide/main/LICENSE`
- **License:** ISC License (Lucide) / MIT License (listed icons derived from Feather)
- **Standalone copy:** [assets/icons/Lucide-LICENSE.txt](assets/icons/Lucide-LICENSE.txt)

```text
ISC License

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

---

The following Lucide icons are derived from the Feather project:

airplay, alert-circle, alert-octagon, alert-triangle, aperture, arrow-down-circle, arrow-down-left, arrow-down-right, arrow-down, arrow-left-circle, arrow-left, arrow-right-circle, arrow-right, arrow-up-circle, arrow-up-left, arrow-up-right, arrow-up, at-sign, calendar, cast, check, chevron-down, chevron-left, chevron-right, chevron-up, chevrons-down, chevrons-left, chevrons-right, chevrons-up, circle, clipboard, clock, code, columns, command, compass, corner-down-left, corner-down-right, corner-left-down, corner-left-up, corner-right-down, corner-right-up, corner-up-left, corner-up-right, crosshair, database, divide-circle, divide-square, dollar-sign, download, external-link, feather, frown, hash, headphones, help-circle, info, italic, key, layout, life-buoy, link-2, link, loader, lock, log-in, log-out, maximize, meh, minimize, minimize-2, minus-circle, minus-square, minus, monitor, moon, more-horizontal, more-vertical, move, music, navigation-2, navigation, octagon, pause-circle, percent, plus-circle, plus-square, plus, power, radio, rss, search, server, share, shopping-bag, sidebar, smartphone, smile, square, table-2, tablet, target, terminal, trash-2, trash, triangle, tv, type, upload, x-circle, x-octagon, x-square, x, zoom-in, zoom-out

The MIT License (MIT) (for the icons listed above)

Copyright (c) 2013-present Cole Bemis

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

---

## Bundled Schema & Reference Tooling

### Kiwi Schema Runtime (`assets/kiwi/fig.kiwi.bin`)
- **Source:** `@open-pencil/kiwi` v0.18.0 (`NOTICE`)
- **License:** MIT License

```text
Kiwi schema runtime

Copyright (c) 2016-2023 Evan Wallace

This package includes an adapted implementation of the JavaScript Kiwi schema
runtime from:

https://github.com/evanw/kiwi

The original implementation is licensed under the MIT License:

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is furnished
to do so, subject to the following conditions:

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
- **Source:** `@open-pencil/cli` v0.18.0 (`LICENSE`)
- **License:** MIT License

```text
MIT License

Copyright (c) 2026 Danila Poyarkov and OpenPencil contributors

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

---

## Pure-Rust Core Dependencies

### `tiny-skia` / `tiny-skia-path` (`0.12.0`)
- **Source:** `tiny-skia-0.12.0/LICENSE` (byte-identical to `tiny-skia-path-0.12.0/LICENSE`)
- **License:** `BSD-3-Clause`

```text
Copyright (c) 2011 Google Inc. All rights reserved.
Copyright (c) 2020 Yevhenii Reizner All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.

  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

  * Neither the name of the copyright holder nor the names of its
    contributors may be used to endorse or promote products derived
    from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### `taffy` (`0.16.1`)
- **Upstream source:** `https://raw.githubusercontent.com/DioxusLabs/taffy/main/LICENSE`
- **License:** `MIT`

```text
MIT License

Copyright (c) 2018 Visly Inc.
Copyright (c) 2026 Taffy Authors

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

### Direct Dependency License Table
Exact resolved versions and SPDX license expressions from `cargo metadata --locked --format-version 1` (24 direct dependencies):

| Crate | Version | SPDX License | Kind |
| --- | --- | --- | --- |
| `base64` | `0.22.1` | `MIT OR Apache-2.0` | normal |
| `cosmic-text` | `0.19.0` | `MIT OR Apache-2.0` | normal |
| `crc32fast` | `1.5.6` | `MIT OR Apache-2.0` | normal |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | normal |
| `hex` | `0.4.3` | `MIT OR Apache-2.0` | normal |
| `image` | `0.25.10` | `MIT OR Apache-2.0` | normal |
| `kurbo` | `0.13.2` | `Apache-2.0 OR MIT` | normal |
| `png` | `0.18.1` | `MIT OR Apache-2.0` | normal |
| `quick-xml` | `0.41.0` | `MIT` | normal |
| `regex` | `1.13.2` | `MIT OR Apache-2.0` | normal |
| `resvg` | `0.50.0` | `Apache-2.0 OR MIT` | normal |
| `roxmltree` | `0.21.3` | `MIT OR Apache-2.0` | normal |
| `rustix` | `1.1.6` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | normal (`cfg(unix)`) |
| `ruzstd` | `0.8.3` | `MIT` | normal |
| `serde` | `1.0.230` | `MIT OR Apache-2.0` | normal |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | normal |
| `sha2` | `0.11.3` | `MIT OR Apache-2.0` | normal |
| `svgtypes` | `0.16.2` | `Apache-2.0 OR MIT` | normal |
| `taffy` | `0.16.1` | `MIT` | normal |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` | dev |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | normal |
| `tiny-skia` | `0.12.0` | `BSD-3-Clause` | normal |
| `toml` | `0.8.23` | `MIT OR Apache-2.0` | normal |
| `usvg` | `0.50.0` | `Apache-2.0 OR MIT` | normal |
