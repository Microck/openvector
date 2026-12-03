# JSON engine stages

Source baseline: `Microck/openvector` commit `36fefd1783a0d1c9300975ad33878cd3165ff48e`; opaque-pixel pipeline below was exercised with published CLI 0.1.8.

Contents: [Data rules](#data-rules) · [Settings resolver](#settings-resolver) · [Command schemas](#command-schemas) · [Image analysis](#image-analysis) · [Geometry and export](#geometry-and-export) · [Complete stage pipeline](#complete-stage-pipeline) · [Sources](#sources).

## Data rules

Invoke `openvector COMMAND input.json`, or `openvector COMMAND -` with JSON on stdin. `fill` also requires two positional integers. There are no output/format options on these commands: capture stdout. Numeric stages return JSON; `export-*` returns raw file bytes. Errors use stderr and exit 1. Each call creates a fresh session; carry required state explicitly.

Use the correct color representation:

| Data | Representation |
|---|---|
| `bgra` raster | Flat row-major bytes, four channels per pixel: blue, green, red, alpha; length `width * height * 4`. |
| Input/output `palette` | Flat normalized BGRA floats, four values in `[0,1]` per color. |
| Region `bgra` inside geometry | Four byte channels, not normalized floats. |
| Segmentation `indices` | One connected-region identifier per pixel. |
| Palette assignment `indices` | One color identifier per pixel; do not substitute for segmentation region identifiers. |

Use decoded/prepared pixels for stage commands, never encoded PNG/JPEG bytes. No CLI `decode` command exists. Use the installed package's `decodeImage` only when decoding is necessary, then preserve the preparation/alpha conventions for the selected pipeline. A manually assembled low-level pipeline does not automatically reproduce the high-level document's classification, preprocessing, alpha provenance, or retained state. Prefer `vectorize` for normal image files and the document API when those semantics matter.

Keep dimensions, pixel arrays, region labels, palettes, and geometry from the same input/preparation. Classification and contour extraction require at least 2 by 2; positive int32 dimensions/pixel-count limits apply. Do not copy giant raster arrays into chat; process JSON files in the executor.

## Settings resolver

`openvector settings INPUT` takes `stage` plus controls and returns raw numeric engine parameters. These string enums differ from the integer enums in batch/edit/profile document settings.

| Mode/stage | Required fields |
|---|---|
| `stage:"classification"` | No other control is required. |
| Basic palette/segmentation/smoothing/fitting | `mode:"basic"`, `category:"photograph"`, `"artwork-with-blending"`, or `"artwork-without-blending"`; `quality:"high"`, `"medium"`, or `"low"`. Palette additionally permits `category:"unclassified"`. |
| Advanced palette | `mode:"advanced"`, `colorSensitivity:"high"`, `"medium"`, or `"low"`; `antiAlias` boolean. |
| Advanced segmentation | `mode:"advanced"`, `complexity` integer 1–12, `minimumPixels` integer 0–2147483647, `artifactRejection:"none"`, `"moderate"`, or `"aggressive"`; `clusterColors` boolean. |
| Advanced smoothing/fitting | `mode:"advanced"`, `smoothness` and `curveComplexity` integers 1–12, `antiAlias` and `detectCorners` booleans. Both stages validate all four controls. |

Example input:

```json
{"stage":"segmentation","mode":"advanced","complexity":6,"minimumPixels":0,"artifactRejection":"moderate","clusterColors":true}
```

For `segment`, `trace-contours`, `smooth-contours`, and `fit-contours`, put those resolver controls under `settings` and omit `stage`; the command sets it. Do not supply raw resolved numeric parameters under `settings`. Conversely, `analyze-image.parameters` requires raw numeric parameters, not document controls. Unknown JSON keys are not uniformly rejected by stage readers; a command accepting a key does not establish that it affects processing.

## Command schemas

| Command | Required JSON | Result |
|---|---|---|
| `settings` | Resolver controls above | Raw parameter object. |
| `fill MAP SEED REPLACEMENT` | `{width,height,segments}` with one signed int32 label per pixel | `{width,height,segments}` after four-connected flood fill. Seed is a row-major pixel index; replacement must differ from its current value. |
| `assign-palette` | `{bgra,palette}` | JSON array of color indices. |
| `generate-palette` | `{bgra,colorCount,bins,connected,antiAlias}` | `{palette,indices,weights,passes}`. `bins` is 8 or 16; `connected`/`antiAlias` are booleans; `colorCount` is positive int32, not the document UI's 24-color cap. Choose a practical count. |
| `refine-palette` | `{bgra,palette,antiAlias}` | `{palette,indices,weights,passes}`. |
| `analyze-image` | See below | Classification, working dimensions, palette candidates, random state. |
| `segment` | `{width,height,bgra,settings}`, optional normalized `palette` | `{indices,counts,palette,colorIndices}`. |
| `trace-contours` | Same as `segment` | Raw shared `{nodes,regions}` graph. It performs segmentation itself; it does not accept a segmentation result as its entire input. |
| `smooth-contours` | `{width,height,bgra,indices,palette,geometry,settings}` | `{geometry,penaltyCounts}`. Use segmentation region indices and palette, plus matching raw contour geometry. |
| `fit-contours` | `{geometry,settings}` | Fitted graph. Use `geometry` from smoothing's result, not the entire smoothing wrapper. |
| `export-svg`, `export-eps`, `export-pdf`, `export-ai`, `export-dxf`, `export-emf` | Fitted graph wrapped as `{geometry,width,height,...}` | Raw format bytes; not a JSON string or base64. |

For `generate-palette` and `refine-palette`, `antiAlias:true` additionally requires `width` and `height` for weighted analysis. Unweighted operation does not require dimensions. If segmentation resolver output enables `shadowing` (advanced `artifactRejection:"none"`), supply top-level integer `shadowControl`. Match the native filename rules: normalize lowercase `.jpg` to `.jpeg` and `.tif` to `.tiff`, then use 0 for `.gif`, 1 for `.jpeg`, 2 for `.png`, or -1 otherwise. Comparisons are case-sensitive; preserve the real filename. Do not select a different rejection setting merely to avoid this input.

Example flood fill:

```sh
printf '%s\n' '{"width":2,"height":2,"segments":[0,1,1,0]}' | openvector fill - 0 7
```

Result: segments `[7,1,1,0]`; diagonal contact does not connect the zero-valued pixels.

## Image analysis

Supply this shape, with actual decoded pixel data:

```text
{
  width, height, bgra,
  hasAlpha: boolean,
  extension: string,
  mode: integer 0..3,
  amount: integer 0..3,
  parameters: resolved numeric parameters plus shadowing/clusterColors booleans,
  paletteControls: {bins: 8|16, connected: boolean, costPerColor: finite float32}
}
```

`mode:0, amount:0` selects the base preparation. For an explicit analysis request, obtain `parameters` from `settings {"stage":"classification"}` and add deliberate `shadowing`/`clusterColors` switches; the resolver's result does not include them. Keep `Shared::is_anti_aliased` equal to 0 or 1. Existing edge scale/floor values in resolved parameters are required for analysis. Use the actual extension, such as `.png`.

Read `imageClassification:{label,imageType,quality}`, `imageTypeCode`, `antiAlias`, `width`, `height`, `paletteClassification:{label,mode,colorCount}`, `candidates`, and `randomState`. Candidate entries contain `colorCount`, `palette`, `weights`, `error`, `colorCost`, `recommendationScore`. The returned dimensions describe the working image; the result does not include prepared pixel arrays or a reusable document session.

## Geometry and export

Preserve complete graph objects. These are shared topology, not independent path lists:

```text
Raw/smoothed geometry:
  nodes: [{x,y,kind,flags}, ...]
  regions: [{pixelCount,colorIndex,bgra,parent,contour,boundary,neighbors}, ...]
  boundary entries: three integers per contour sample

Fitted geometry:
  cubicStorageSlots: integer
  cubics: [{index,points:[x0,y0,x1,y1,x2,y2,x3,y3]}, ...]
  nodes: [{x,y,kind,cubic}, ...]
  regions: [{pixelCount,colorIndex,bgra,parent,contour,edges}, ...]
  edge: [index,type,neighbor,firstNode,lastNode,firstSample,lastSample]
```

Let the engine create and validate node/cubic/region identifiers, parent links, contours, and edges. Do not round/reorder identifiers or reinterpret `colorIndex` as a region ID. Export requires completed fitted geometry, not raw contours, an SVG path array, or a full document snapshot.

| Export field | Contract |
|---|---|
| `geometry`, `width`, `height` | Fitted graph and positive int32 source dimensions. |
| `outputWidth`, `outputHeight` | Optional positive int32 pair; both or neither. Set both for a desired vector output size. |
| `hiddenRegions` | Optional list of existing nonnegative region IDs. |
| `layout` | `stacked` default for these stage exports; `cutouts` or `grouped-cutouts`. Set explicitly to match high-level defaults. |
| `thinStroke` | Boolean, default false. |
| EPS `compact`, `creationDate` | Boolean compact default false; optional 1–255 printable ASCII characters on one line. |
| DXF `palette`, `curveMode` | Segmentation palette is required. Curve mode `splines`, `sparse-lines`, or default `dense-lines`. |
| EMF `referenceDevice` | `{pixels:[x,y],millimeters:[x,y],micrometers:[x,y]}`; each component positive int32. Use actual or deliberately selected reference-device measurements, not inferred physical dimensions. |

Do not pass `onProgress` in JSON; the CLI rejects it because a JSON value cannot be a function. Raw PDF/EMF output must stay binary. A single fitted graph can be exported repeatedly without retracing; retain its dimensions and palette. There is no `export-png` stage command: bitmap rendering is exposed by `vectorize` and the document API.

## Complete stage pipeline

Use this small opaque black/white fixture to exercise the exact CLI schemas. For real assets, replace only the prepared image/palette inputs with validated data and choose appropriate controls. Run in a fresh output directory; exclusive writes below refuse existing files.

```js
import { spawnSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const cli = ['openvector']; // Or [process.execPath, '/absolute/path/bin/openvector.mjs'].
function run(command, input, json = true) {
  const result = spawnSync(cli[0], [...cli.slice(1), command, '-'], {
    input: JSON.stringify(input), maxBuffer: 128 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command}: ${result.stderr.toString()}`);
  return json ? JSON.parse(result.stdout.toString('utf8')) : result.stdout;
}

const width = 16, height = 16, bgra = [];
for (let y = 0; y < height; y++) {
  for (let x = 0; x < width; x++) {
    bgra.push(...(x < 8 ? [0,0,0,255] : [255,255,255,255]));
  }
}
const segmentationSettings = {
  mode:'advanced', complexity:5, minimumPixels:0,
  artifactRejection:'moderate', clusterColors:false,
};
const curveSettings = {
  mode:'advanced', smoothness:6, curveComplexity:6,
  antiAlias:false, detectCorners:true,
};
const prepared = {
  width, height, bgra, palette:[0,0,0,1, 1,1,1,1],
  settings:segmentationSettings,
};
const segmented = run('segment', prepared);
const contours = run('trace-contours', prepared);
const smoothed = run('smooth-contours', {
  width, height, bgra, indices:segmented.indices,
  palette:segmented.palette, geometry:contours, settings:curveSettings,
});
const fitted = run('fit-contours', {
  geometry:smoothed.geometry, settings:curveSettings,
});
const document = {
  geometry:fitted, width, height, palette:segmented.palette,
  layout:'grouped-cutouts', hiddenRegions:[],
};
for (const format of ['svg','pdf','eps','ai','dxf']) {
  const bytes = run(`export-${format}`, document, false);
  writeFileSync(`traced.${format}`, bytes, {flag:'wx'});
}
```

The paired segmentation/trace calls use identical prepared input and explicit settings; trace computes segmentation again because the CLI exposes no separate contour-extraction-from-segmentation command. For large assets or retained random/state continuity, use the installed document API to avoid redundant work.

For a headless EMF export, attach verified `referenceDevice` metrics to `document`, call `run('export-emf', document, false)`, and write its buffer. To compare output sizes, reuse `document` with both `outputWidth` and `outputHeight`; do not retrace solely to resize vectors.

## Sources

- [Exact native stage schemas](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector-cli/src/numeric.rs).
- [Resolver validation and enums](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/settings.rs), [image analysis](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/image_pipeline.rs), [palette generation](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/palette.rs), [filename/shadow context](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/image_input.rs).
- [Contour topology](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/contours.rs), [fitted topology](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/contour_fitting.rs), [export validation](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/vector_output.rs).
- [Public types](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/npm/index.d.mts), [usage and stage examples](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/usage.md).
