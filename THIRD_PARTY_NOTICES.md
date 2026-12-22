# Third-party notices

FrameForge is licensed under the GPLv3 (see `LICENSE`). The components
below were reimplemented from or derived from other projects and carry their
original notices.

Every Linux package also ships a generated `THIRD_PARTY_NOTICES.txt` in
`/usr/lib/FrameForge/` (inside the AppImage, `usr/lib/FrameForge/`). It
repeats this file and adds the licences of the Rust crates the binary is
built from and of the bundled Tesseract English model. In the AppImage it also
lists every bundled shared library with the copyright file and source package
of the distribution package it came from. The release workflow generates it
with `scripts/make-notices.sh` and `scripts/fix-appimage.sh --notices`.

## WFHelper: arbitration run parser, vitus model and window search

`src-tauri/src/arbitration.rs` reimplements the EE.log marker set, run
counting rules and vitus-essence model of WFHelper
(<https://github.com/WFHelper/WFHelper>, `services/arbiRunParser.ts` and
`config/shared/arbiMath.ts`). The vitus model there follows
<https://svesk.github.io/arbi>. `src-tauri/src/capture/wlr/edges.rs` is ported
from WFHelper's `services/gameWindowLocate.ts`. The curated EE.log excerpts under
`src-tauri/tests/fixtures/arbitration/` include WFHelper's test fixtures.

```
MIT License

Copyright (c) 2026 WFHelper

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

## browse.wf: arbitration rotation feed and node tiers

`src-tauri/src/arbitrations.rs` reads the arbitration rotation from the
community feed at <https://browse.wf/arbys.txt> and vendors the Vitus ratings
of `calamity-inc/browse.wf` (`supplemental-data/arbyTiers.js`) as the `tier`
table for schedule entries.

```
MIT License

Copyright (c) 2025 Calamity, Inc.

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
