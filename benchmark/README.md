# Vectorizer benchmark

A benchmark for image-to-SVG vectorizers that anyone can rerun. It traces a set of openly
licensed images with each engine at its default settings, draws every SVG in a pinned headless
Chromium, and scores it against the source.

Latest public-set results: [results/public/results.md](results/public/results.md), with every
row in [results.csv](results/public/results.csv) and side-by-side crops in
[viewer.html](results/public/viewer.html) (open it from a checkout).

## Conflict of interest

OpenVector's authors maintain this benchmark, and OpenVector is one of the engines it ranks.
Treat it accordingly. What is here to keep it honest:

- Every public image, script and number is in the repository, and one command traces and
  scores it all again, so each row can be checked.
- The engines run at their defaults. OpenVector gets no option the others do not get.
- Part of the image set is hidden (see [Hidden set](#hidden-set)). **OpenVector's own tuning
  must never use the hidden set**: no reading its images, no per-image scores, no picking
  between builds by its result.
- The results page lists where OpenVector loses, not only where it wins.

OpenVector was not tuned on these images before the first run. From now on the public set is
visible to its developers, so over time treat public-set gains with more suspicion than
hidden-set ones.

## Run it

Needs Node 24, and Potrace and AutoTrace on the `PATH` for those two engines. An engine that is
not installed is skipped and named in the report.

```bash
cargo build --release --manifest-path ../rust/Cargo.toml -p openvector-cli
npm ci
npx playwright install chromium
npm run bench
```

`npm run bench` traces the public set with every installed engine, scores the SVGs and rewrites
`results/public/`: `results.md`, `results.csv`, `viewer.html` with its `tiles/`, and `run.json`.
The traced SVGs go to `svg/<engine>/` and are reused on the next run while the image, the engine
version and its settings are unchanged (`--fresh` traces everything again).
They are a local cache and are not committed: the public set's come to about 375 MB.

```bash
node bench.mjs --only 'photo-'                 # images whose id matches
node bench.mjs --engines openvector,vtracer    # some engines
node bench.mjs --set /path/to/set --out /path/to/results   # another set, such as the hidden one
npm test                                       # the metric math
```

Versions are pinned: Playwright and the Chromium build it downloads, VTracer and ImageTracer.js
by `package-lock.json`; `run.json` and the top of `results.md` record the Node, Playwright,
Chromium and engine versions each run used. The committed run used Potrace 1.16 and AutoTrace
release 0.31.10, which reports itself as version 0.40.0. Another Chromium build can move the last
digits, because its rasterizer does the anti-aliasing.

## Images

145 images in eight categories. Each has its source URL, author, license, processing steps and
SHA-256 in a `manifest.json`.

| Category | Public | Hidden | What is in it |
|---|---:|---:|---|
| Flat logos and marks | 14 | 6 | Simple Icons, Devicon, national flags |
| Line art and engravings | 15 | 6 | Engravings, woodcuts and etchings from the Art Institute of Chicago, patent drawings, Lucide and Fluent line icons |
| Flat illustration | 12 | 5 | Twemoji, Fluent Emoji flat, Openclipart cartoons |
| Gradients and shaded icons | 13 | 6 | Fluent Emoji color, Tango icons, shaded Openclipart art |
| Photos | 13 | 6 | CC0 photographs from Wikimedia Commons |
| Low-quality JPEGs | 11 | 5 | JPEG copies of other set members at quality 10 to 40 |
| Small icons (48 px or less) | 12 | 5 | The sources above at 16 to 48 px |
| Transparent-background art | 11 | 5 | Fluent Emoji 3D, molecule renders, emoji on a clear background |
| **Total** | **101** | **44** | |

Licenses are CC0, public domain, CC BY 4.0, MIT and ISC only. Share-alike, non-commercial and
no-derivatives sources are left out, because the sets hold resized and recompressed copies.
Logos and flags are free artwork but stay trademarks or insignia of their owners. The public
set is 5.5 MB. Photographs and scans are scaled down to 512 px on the long side, and SVG sources
are drawn at 16 to 384 px; the manifest says which.

No image is shared with Vectorizely's benchmark or with the sets OpenVector was tuned on
before: the SHA-256 of every file was checked against those folders when the set was built.

### Hidden set

About 30% of each category, picked with a seeded shuffle, is kept out of the repository.
[`sets/hidden.sha256`](sets/hidden.sha256) lists the SHA-256 of every hidden file. Each run
records a set digest (the SHA-256 of that sorted list), so a hidden-set result can show which
set it was measured on without showing the images.

- The maintainers keep the hidden images and their manifest. They are not published, and
  neither are per-image hidden results, since those would describe the images.
- Hidden-set runs report aggregate tables only.
- The hidden set is for checking that public-set results carry over. It is never an input to
  OpenVector development.
- If hidden images leak, or have been looked at for tuning, the set is retired and replaced,
  and the change to `hidden.sha256` shows in the history.

To run it, point the harness at the folder:
`node bench.mjs --set /path/to/openvector-benchmark-hidden --out /path/outside/the/repo`, then
`node tools/sets.mjs verify /path/to/openvector-benchmark-hidden sets/hidden.sha256` to confirm
it is the committed set.

## Method

1. **Same pixels in.** Each engine gets the image file, or its decoded RGBA pixels for the
   engines that run in-process. AutoTrace and Potrace cannot read transparency, so they get the
   image flattened onto white.
2. **One renderer.** Every SVG is drawn by the same pinned headless Chromium at the source's own
   pixel size. Nothing is resampled: scaling a 48 px icon up to a fixed size before comparing
   blurs the reference, and an engine then scores better by copying the blur.
3. **Two backgrounds.** Each metric is computed with source and SVG flattened onto white and
   again onto black. The headline number is the mean of the two. A white rectangle behind
   transparent art costs nothing on white and a lot on black, so it shows up.
4. **Clean references for degraded inputs.** A low-quality JPEG in the set is a recompressed
   copy of another member. Its trace is scored against that clean member, not against the JPEG.
   An engine that reproduces compression blocks and ringing loses points; one that recovers
   the flat shapes gains them.
5. **Failures count.** If an engine crashes, times out (300 s), writes an SVG Chromium cannot
   parse, or embeds a bitmap, the image is scored as an empty SVG. Dropping the row would
   reward failing on hard inputs.

Trace time is recorded in the CSV but not ranked: the engines run in different runtimes
(native, WebAssembly, JavaScript), so their times do not compare.

## Metrics

All of the math is in [`lib/metrics.mjs`](lib/metrics.mjs) and tested in
[`test/metrics.test.mjs`](test/metrics.test.mjs).

| Metric | What it is | Why |
|---|---|---|
| ΔE00 | CIEDE2000 color difference per pixel, averaged over the image. Reported per image, and as mean and median across images. | It tracks perceived color difference better than CIE76, which overweights saturated colors. Tested against the 34 reference pairs of Sharma, Wu and Dalal (2005). |
| SSIM | Structural similarity of the luma planes, 8 x 8 windows. | Mean color error cannot tell a clean shape from a smeared one with the same average. SSIM compares local structure. |
| Edge F1 | Edge pixels (Sobel gradient of L* of at least 5 per pixel) of source and SVG, matched within one pixel; the harmonic mean of precision and recall. | It asks whether edges are where the source has them. Bands, halos and extra contours cost precision; lost detail costs recall. |
| Leak | Share of fully opaque source pixels the SVG leaves less than 98% opaque. | These are the white dots and seams between shapes. Same definition as Vectorizely's scorer. |
| Anchors | Path and polygon points in the SVG. | The points a person would edit. Shape counts mislead, because engines pack outlines into paths differently. |
| Bytes | The SVG as written, not minified or compressed. | File size as delivered. |

The results also give:

- **Mean and median side by side**, overall and per category. One broken export can move a
  mean a long way; the median shows the typical image.
- **Four decimals**, so near ties are visible as near ties instead of collapsing at two.
- **95% bootstrap intervals** of each mean (10,000 resamples of the images, fixed seed).
- **Paired gaps against OpenVector** on the same images, each with its own bootstrap interval.
  When the interval includes zero, this set cannot separate the two engines on that metric.
- **Quality against anchors.** An engine is on the frontier when no other has both fewer
  median anchors and lower mean ΔE00. Low error bought with many times the anchors is a
  trade, not a plain win.

## Engines

| Engine | Adapter | Settings |
|---|---|---|
| OpenVector | [`engines/openvector.mjs`](engines/openvector.mjs) | `openvector vectorize`, no options |
| VTracer | [`engines/vtracer.mjs`](engines/vtracer.mjs) | library defaults (the WebAssembly build its authors publish) |
| ImageTracer.js | [`engines/imagetracer.mjs`](engines/imagetracer.mjs) | the `default` preset |
| AutoTrace | [`engines/autotrace.mjs`](engines/autotrace.mjs) | command-line defaults, and a second run with `-color-count 16` |
| Potrace | [`engines/potrace.mjs`](engines/potrace.mjs) | defaults on the image thresholded at 50% gray; line art only |

Potrace traces black and white, so it runs on the line art category and is reported in its own
table next to the color engines.

### Add an engine

Add a file to `engines/` that default-exports an object (or an array of them):

```js
export default {
  id: 'myengine',              // folder name for its SVGs and its key in the CSV
  name: 'My Engine',
  set: 'color',                // 'bw' runs on the line art category only
  settings: 'defaults',        // shown in the results
  version: () => '1.2.3',      // return null when the engine is not installed
  trace: (image) => svgString, // may be async
};
```

`image` has `file` (path), `width`, `height`, `rgba` (8-bit, not premultiplied), `ppm()` and
`pbm()` (the image flattened onto white as binary PPM, or as a 50% threshold bitmap),
`scratch` (a temporary folder) and `timeout` (milliseconds to pass to a child process). Use the
engine's defaults, or say in `settings` what you changed and why.

Cached traces are reused while the image, `version()` and `settings` stay the same. An engine
whose builds can share a version number adds `build: () => string` that differs between them
(OpenVector returns its binary's hash), so traces from another build are made again.

### Hosted tools: imported results

Tools that only exist as a website cannot be scripted here, and some forbid it. Their SVGs can
still be scored. Trace each image of a set by hand at the tool's defaults and save the files as:

```
imported/<engine-id>/engine.json           {"name": "Tool", "settings": "defaults, 2026-12-01", "terms": "https://…"}
imported/<engine-id>/public/<image-id>.svg
```

`npm run bench` then scores them like any other engine and marks them as imported. An image
with no file is scored as a failure, so trace the whole set. `imported/` is ignored by git;
commit a folder only when the tool's terms allow publishing its output and scores.

The terms were read on 2026-11-30:

| Tool | Terms | Status |
|---|---|---|
| [Vectorizer.AI](https://vectorizer.ai/policies/terms) | Forbid automated access, "evaluation, benchmarking" of the service, and using its results to "develop, improve, or validate systems that compete with" it. Free output is a watermarked preview. | **Excluded.** Its exports must not be scored or published here. |
| [Vectorizer.com](https://www.vectorizer.com/terms) | Allow use "for any purpose, personal or commercial", and forbid integrating the service into an application. | May be imported from manual downloads. The harness must never call the site. Not in the committed results yet. |
| [Vectorizely](https://vectorizely.com/terms) | Tracing runs in the browser and "you keep all rights" to the files; nothing restricts publishing them. | May be imported. Not in the committed results yet. |
| Others (Adobe Express, Photopea, Recraft, and so on) | Not reviewed. | Leave out of committed results until their terms have been read and recorded here. |

No committed result comes from a hosted tool. Never pay for a tier, and never remove a
watermark, to get exports for this benchmark.

## Add images

`tools/sets.mjs` fetches, processes and records images. Write a sources file:

```json
{
  "packs": { "lucide": { "base": "https://cdn.jsdelivr.net/npm/lucide-static@0.468.0/icons/", "page": "https://github.com/lucide-icons/lucide", "author": "Lucide contributors", "license": "ISC" } },
  "images": [
    { "id": "line-lucide-key", "category": "lineart", "from": { "pack": "lucide", "path": "key.svg" }, "render": { "long": 256, "background": "#ffffff" } },
    { "id": "photo-heron", "category": "photo", "from": { "commons": "File:Example heron.jpg" }, "render": { "long": 512, "format": "jpeg", "quality": 0.9 } },
    { "id": "lowq-photo-heron-q20", "category": "lowq", "from": { "derive": "photo-heron" }, "render": { "format": "jpeg", "quality": 0.2 } }
  ]
}
```

Then `node tools/sets.mjs collect sources.json sets/public`. It refuses licenses outside the
allow-list, SVGs that embed bitmaps or need fonts, and takes author and license for Wikimedia
Commons and Art Institute of Chicago entries from their APIs. Rules for new images:

- Pick them before looking at how any engine does on them, and never drop one because of a
  result.
- Keep categories balanced, and add to the hidden set in the same proportion
  (`node tools/sets.mjs split` does the seeded split for a new batch).
- Rerun the whole benchmark afterwards. Results on different sets do not compare.

## What differs from Vectorizely's benchmark

This started from the [Vectorizely benchmark](https://vectorizely.com/vectorizer-benchmark/)
(MIT), which OpenVector was measured with before. Changes, and the reason for each:

| Vectorizely | Here | Reason |
|---|---|---|
| 20 images, all public | 145 images, 44 of them hidden | Twenty public images are easy to overfit, and OpenVector had been tuned on them. |
| CIE76 ΔE only | ΔE00, SSIM, edge F1 | One color average says nothing about shape. |
| Scored at 640 px after resampling | Scored at the source's pixel size | Resampling blurs the reference. |
| On white only | On white and on black | An opaque white fill on transparent art is invisible on white. |
| JPEG inputs scored against themselves | Scored against the clean original | Copying artifacts should not pay. |
| Mean ΔE at two decimals | Mean, median, four decimals, bootstrap intervals, paired gaps | One outlier swung the mean, and ties hid differences. |
| No account of anchors against quality | Frontier table and plot | Quality at 50 times the anchors is not the same result. |

## Limits

- No metric here judges curve quality directly: smoothness, well-placed corners, or how
  pleasant a path is to edit. Anchor counts and edge F1 are proxies.
- Pixel metrics favor engines that keep every tone. A deliberately simplified trace of a photo
  scores worse even when a person would prefer it.
- 145 images is still small. Categories hold 16 to 21 images, so per-category intervals are
  wide; read the per-category tables as leads, not rankings.
- Defaults are not best settings. An engine tuned per image would do better than its row here.

## Credits and licenses

Benchmark code: MIT, like the rest of this repository. The leak definition, the anchor count,
the viewBox fix for SVGs without one, the crop picker and the AutoTrace and Potrace invocations
follow the [Vectorizely benchmark](https://vectorizely.com/vectorizer-benchmark/) (MIT,
copyright 2026 Vectorizely); the code was rewritten for this harness. Images: see
[`sets/public/manifest.json`](sets/public/manifest.json) for the source, author and license of
each. Twemoji images are CC BY 4.0, copyright Twitter, Inc and other contributors. Fluent Emoji
are MIT, copyright Microsoft Corporation.
