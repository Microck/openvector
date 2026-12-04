# Setup, formats, and API escape hatches

Source baseline: OpenVector 0.1.8, commit `36fefd1783a0d1c9300975ad33878cd3165ff48e`.

## Contents

- [Discover and install](#discover-and-install)
- [Choose input and output](#choose-input-and-output)
- [Layouts and physical size](#layouts-and-physical-size)
- [Use the Node API when it saves work](#use-the-node-api-when-it-saves-work)
- [Troubleshooting](#troubleshooting)
- [Sources](#sources)

## Discover and install

Check the executable that will actually run: `openvector --version`, `openvector --help`, and the selected command's `--help`. In an existing npm project, prefer its installed `node_modules/.bin/openvector` or `node node_modules/openvector/bin/openvector.mjs`; avoid an unqualified `npx` discovery call that can fetch an unintended version. Inspect `package.json`/lockfile for the selected package version. If using a source checkout, its launcher is `node bin/openvector.mjs` and it still requires compiled native artifacts.

When installation is needed, use the project's package manager and existing dependency policy. For a new disposable npm environment:

```sh
npm install openvector@0.1.8
./node_modules/.bin/openvector --version
./node_modules/.bin/openvector vectorize input.png --output output.svg
```

The pinned version is the inspected baseline, not a claim that it remains newest. Verify a newer version's local help and source before adding flags. For an explicitly global installation, `npm install -g openvector@0.1.8` exposes `openvector` on PATH.

The npm launcher requires Node.js 22.19 or later. The published package includes native CLI/addon artifacts for Linux x64 and arm64, macOS x64 and arm64, and Windows x64. Windows ARM64 uses x64 Node.js for the shipped binary. Alpine/musl and native Windows ARM64 artifacts are not included. Linux releases are built/tested on Ubuntu 24.04; do not assume arbitrary older distributions work.

The loader uses Node's `process.platform` and `process.arch`, then resolves `native/<platform>-<arch>/openvector[.exe]`. There is no JavaScript engine fallback, install-time binary download, or build-on-import. The npm install does not require Rust when matching native artifacts are present. The GUI is a separate download.

For an authorized source build, the repository documents Node.js 22.19+, npm, Git, Rust/Cargo with `rust-docs`, and a C compiler/linker. Use `npm ci`, then `npm run build`; this builds the CLI and Node addon, not the GUI. Building can also require locked external Cargo/Git dependencies and platform toolchain notices. Read [building.md](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/building.md) for cross-compilation; do not substitute the reference JavaScript engine when native execution is unavailable.

## Choose input and output

Decoders accept PNG, JPEG, BMP, GIF, and TIFF bytes. A filename influences classification/shadow-processing context even though image decoding detects the byte format. For stdin use `vectorize - --filename original.png`; preserve the actual filename and suffix case. The CLI normalizes lowercase `.jpg` to `.jpeg` and `.tif` to `.tiff`; source suffix comparisons remain case-sensitive. Do not assume WebP, AVIF, PDF, SVG, remote URLs, animated output, or arbitrary multipage import are supported.

Use local supported files. Preserve the originals when preparing a separate compatible input. Automatic classification needs dimensions of at least 2 by 2. `--shrink-source` explicitly reduces images above 1.6 megapixels using block averaging before processing; it can discard fine detail and changes edit coordinates and exported source dimensions. It does not rewrite the input. `--scale` only scales a rendered bitmap after fitting and does not increase tracing detail.

| Output | Use and implementation constraints |
|---|---|
| SVG | General editable/web vector output. Supports alpha and the layout options below; inspect point-based dimensions. |
| PDF | Vector document output; serializer writes PDF 1.4 with alpha resources. Verify in the intended consumer. |
| EPS | PostScript vector output. `--compact` uses abbreviated operators, not a quality setting. A local creation timestamp varies between runs. |
| AI | Illustrator-oriented vector output. Prefer when the receiving application specifically requests AI; do not promise every modern Illustrator feature. |
| DXF | CAD-oriented line/spline entities. `--dxf-mode dense-lines` is default; `sparse-lines` uses fewer line approximations; `splines` exports cubic spline entities. Verify receiver support and imported scale. |
| EMF | Metafile vector output. `vectorize` uses live display pixel/physical metrics. For a headless environment, use `export-emf` with explicit `referenceDevice` metrics and fitted geometry. |
| PNG | Rasterization of fitted paths; choose for a preview or transparent bitmap. |
| JPEG/BMP/TIFF | Rasterization of fitted paths; use `--flatten` only when accepting non-PNG transparency loss. |

`vectorize` supports every row. `batch` supports only SVG, EPS, PDF, AI, DXF and defaults to AI. Use a controlled loop of `vectorize` for EMF/bitmap batches or per-image edit plans. Always choose batch `--format` and `--output-dir` explicitly; defaults may not match the task.

With `vectorize`, the output suffix selects the format, `--format` overrides it, and stdout defaults to SVG. Keep suffix and explicit format consistent for downstream tools. Vector options cannot accompany bitmap output. `--scale` is positive and finite, defaults to 1, and is bitmap-only. `--flatten` is invalid for PNG and vector formats; it is not a recolor or universal white-background control.

Use `--output` rather than shell redirection for normal deliverables: shell redirection can truncate an existing path before OpenVector's safety checks run. Binary stdout must be captured as bytes, not decoded as UTF-8. Create output folders first. Do not use an input, profile file, recent settings file, or edit plan as the destination.

## Layouts and physical size

| Layout | Geometry organization |
|---|---|
| `stacked` | Emit outer shapes without cutting child-hole paths; shapes can overlap in drawing order. |
| `cutouts` | Emit hole subpaths in enclosing shapes. |
| `grouped-cutouts` | Cutouts ordered/grouped by exact color; DXF uses color layers. Default for high-level conversion and Node export. |

Standalone `export-*` commands default to `stacked`, unlike `vectorize`, `batch`, and Node `saveVector`. Set `layout` explicitly when matching workflows.

Do not equate SVG cutouts with guaranteed nonoverlapping manufacturing paths. The current SVG writer can add opaque backing paths beneath holes to suppress seams. `--thin-stroke` adds same-color strokes (SVG width `0.09375`) and changes that backing behavior; it is not a centerline-tracing option. Inspect resulting paths before using them as cut geometry.

SVG root dimensions are points at 72 points/inch. A 48x48 source yields `width="48pt" height="48pt" viewBox="0 0 48 48"`, displaying as 64x64 CSS pixels at 96 DPI. For a 48 CSS-pixel web placement, specify CSS width/height of `48px` while retaining the viewBox. A 1x bitmap export uses 48x48 pixels. Do not call this a tracing-scale defect or invent a `--dpi` flag.

Only standalone export JSON exposes `outputWidth` and `outputHeight`, supplied as a pair of positive int32 values. High-level `vectorize` does not expose vector width/height flags. For exact print sizing, compute the desired dimensions, use the supported export layer or a deliberate SVG sizing adjustment, and validate in the target application.

## Use the Node API when it saves work

Prefer the CLI for ordinary conversion and plans. Use Node for one conversion with many outputs, inspecting classification/region metadata, choosing generated palettes, progress/cancellation, or retaining document caches and edit state. The public package has one root export; do not import imaginary `openvector/cli` or `openvector/core` subpaths.

### Convert once, export several times

```js
import { readFileSync, writeFileSync } from 'node:fs';
import { CoreSession } from 'openvector';

const session = new CoreSession();
const document = session.createDocument();
document.setSource(readFileSync('input.png'), 'input.png');
const result = document.runAutomatic({ extension: '.png' });
if (result.fitting.status !== 0 || !result.state.fittingComplete) {
  throw new Error('Fitting did not complete');
}
for (const filename of ['result.svg', 'result.pdf']) {
  const saved = document.saveVector(filename, { layout: 'grouped-cutouts' });
  if (saved.status !== 0 || saved.error) {
    throw new Error(saved.error?.message ?? `Export failed: ${saved.status}`);
  }
}
writeFileSync('preview.png', document.exportBitmap('png', 2), { flag: 'wx' });
```

Use fresh destinations. `saveVector` creates a new file without overwriting; both `status` and `error` must be checked. DXF/EMF open failures can have status 0 with a non-null error. API suffix matching is exact lowercase. Export methods require fitted geometry.

`setSource` receives encoded bytes and a filename; it does not read the file. `decodeImage(bytes)` returns `{width,height,bgra,hasAlpha,format}`. `runAutomatic` requires `extension` including the dot; normalize `.jpg`/`.tif` as the CLI does. `runAutomatic` chooses classification/background and forces basic mode, so use `runBatchImage` or explicit `runTask`/profile replay for controlled advanced processing.

Create documents and runners from the intended `CoreSession`. It retains a random stream across operations; a batch or reused session is not equivalent to independent fresh CLI processes for byte-exact results. Processing is synchronous. Use a worker/process when nonblocking application behavior is required.

### Inspect narrowly

- `snapshot({})`: metadata only, including dimensions, settings, stage keys, availability, cancellation, and random state.
- `snapshot({segmentation:'regions'})`: region metadata without the label plane.
- `snapshot({rasters:['working'],segmentation:'full',contours:true,fitting:true})`: selected large arrays for a concrete analysis.
- `snapshot()` with no argument copies all sections and can be expensive. Requested unavailable sections are `null`; unrequested sections are absent.
- Raster/editor pixels are `Buffer`; labels/counts/color indices are `Int32Array`; palettes are `Float32Array`; masks are `Uint8Array`. Use `Array.from` when constructing JSON for a standalone CLI stage; `JSON.stringify(Buffer)` is not the stage's expected byte-array shape.

`runTask('palette', settingsWithLowerUpper)` exposes candidates. Select/apply a palette through `applyPaletteCommand` or document settings, then run segmentation/smoothing/fitting. Manual palettes use `paletteEncoding: 'straight'` with `runTask` when provenance must be explicit, including a palette numerically equal to one generated earlier. Generated colors can be identified as `premultiplied`. Edit-plan settings do not expose this extra `runTask` field.

Progress options are `{callback(event, checkpoint), capture?}`. Return `true` to continue or `false` to cancel. Use the supplied checkpoint; never call document methods reentrantly inside the callback. Automatic/profile/edit-finish cancellation throws; some individual stages instead return `state.status === 2`. Check cancellation and completion before exporting. A retry on the same document is supported.

For edit lifecycles, profiles, recent collections, and batches, use [npm/index.d.mts](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/npm/index.d.mts) and [docs/usage.md](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/usage.md). `SourceHistory` and `SourceDirectories` are in-memory bookkeeping, not filesystem readers or automatic persistence.

The separate `openvector-wasm` package on this source branch is a browser/worker `convert(bytes,{layout,thinStroke})` -> SVG interface. It does not expose the native CLI's profiles, edit plans, batch controls, stage commands, or non-SVG formats. Do not silently substitute it for missing native capability.

## Troubleshooting

| Symptom | Next useful check |
|---|---|
| Native artifact inaccessible | Check Node platform/architecture, installed package contents and execute permission; use a matching supported package or an explicit source build. |
| `process.execve` unavailable | Check actual Node version; launcher needs 22.19+ on POSIX. |
| Decoder failure / unusual image | Read the matching image-input contract; prepare a separate supported input if conversion is authorized. Do not treat a renamed extension as a byte conversion. |
| Thin one-pixel image fails | Automatic classification and antialiased segmentation need at least 2x2 dimensions. |
| Result larger on the web | Check SVG point units and CSS placement dimensions. |
| EMF parses but renders blank or wrong | Check the actual target renderer, device metrics and record bounds; compare SVG/PDF exported from the same fitted graph. A valid header and exit 0 do not establish rendered compatibility. |
| Lost alpha | Check automatic/batch background choice, hidden regions, and output format. Batch defaults to white; PNG/SVG suit transparent deliverables. |
| No fitted vectors after an edit plan | Check `commit` without `finish`, segmentation without downstream stages, or an auto-detect saved profile. |
| Very large raster export fails | Reduce export scale; scan converter dimensions are bounded at 32767 per axis and buffers can be expensive. The GUI's 10000-pixel size control is not a universal CLI limit. |
| Byte comparison differs | Check CLI/package version, session reuse/order, source filename, palette provenance, settings, layout defaults, and EPS creation date. |

The repository records decoder/parity gaps, including seven failing 16-bit Adam7 PNG comparisons. Treat those as known comparison limits, not a claim that every such image fails. Validate the actual requested output. A successful build, parser check, or file existence check does not establish visual fidelity or full format compatibility.

## Sources

- [Package installation and supported platforms](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/README.md), [native loader](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/npm/native.mjs), [launcher](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/bin/openvector.mjs)
- [CLI/API usage](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/usage.md), [native build](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/building.md), [verification limits](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/verification.md)
- [SVG writer](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/svg.rs), [layout traversal](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/vector_output.rs), [PDF](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/pdf.rs), [DXF](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/dxf.rs)
- [Bitmap transparency rules](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/bitmap_export.rs), [raster limits](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/bitmap_raster.rs), [source shrinking](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/image_resize.rs)
