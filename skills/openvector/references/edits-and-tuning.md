# Edits, tuning, and reproducible profiles

Source baseline: OpenVector 0.1.8, commit `36fefd1783a0d1c9300975ad33878cd3165ff48e`.

## Contents

- [Choose the control surface](#choose-the-control-surface)
- [Edit-plan schema](#edit-plan-schema)
- [Pointer gestures](#pointer-gestures)
- [Background regions](#background-regions)
- [Document controls](#document-controls)
- [Tune in stages](#tune-in-stages)
- [Saved profile records](#saved-profile-records)
- [Sources](#sources)

## Choose the control surface

Use automatic `vectorize` for a baseline. Use `batch --settings` for explicit image categories, fixed color counts, and reusable advanced controls; a batch can contain one file. Use `vectorize --edits` for selected-color palettes, local repair, background removal, or a staged change after automatic processing. Use a saved profile to replay processing controls. Use the Node API when one fitted result must supply several exports, when generated palettes must be inspected/selected, or when checkpoints are needed.

Keep the two settings vocabularies separate. Document settings, edit-plan patches, profiles, and batch files use integer enums described below. Standalone numerical stage commands use string enums such as `mode: "advanced"` and `artifactRejection: "moderate"`; see [stages.md](stages.md).

## Edit-plan schema

Run `openvector vectorize input.png --edits edits.json --output edited.svg`. The plan is a JSON array, applied after automatic conversion or profile replay. Each entry must contain exactly one command selector from `tool`, `gesture`, `action`, `background`, `settings`, or `source`.

| Entry | Required fields and effect |
|---|---|
| `{"tool":"fill","x":8,"y":8,"color":[0,0,1,1]}` | Recolor the connected displayed-color component at the pixel. `x`, `y` are signed int32 integers. |
| `{"tool":"zap","x":8,"y":8}` | Replace the component with neighboring colors chosen against source pixels. It is not a transparent eraser. Fails if the region has no neighboring color. |
| `{"tool":"pencil","from":[1.2,1.3],"to":[13.4,12.5],"color":[0,0,0,1]}` | Draw a sampled stroke between two finite coordinate pairs. No brush-radius field is exposed. |
| `{"gesture":{...}}` | Apply one pointer, tool-selection, or color-selection event; schema below. |
| `{"action":"undo"}` / `redo` / `revert` | Undo, redo, or revert pixel-edit history. |
| `{"action":"begin"}` | Open/re-enter the retained editor; required after a new segmentation pass before subsequent painting. |
| `{"action":"commit"}` | Commit edited pixels without refitting. Changed pixels invalidate contours, smoothing, and fitting. |
| `{"action":"restore-committed"}` | Restore the saved editing checkpoint, or initial history if none exists. |
| `{"action":"leave"}` | Select Pan and leave the interaction; retain pixels/history. |
| `{"action":"finish"}` | Commit pixel edits, smooth, and fit using the selected controls. |
| `{"action":"process","stage":"segmentation"}` | Run one of `classification`, `palette`, `segmentation`, `smoothing`, `fitting`. Palette additionally requires integer `lower`, `upper`, with `2 <= lower <= upper <= 24`. |
| `{"settings":{...}}` | Merge recognized document controls into selected settings. This does not itself run processing. |
| `{"source":"next.png"}` | Load and automatically process another image; resolve relative paths from the plan's directory. Drop the previous palette/background recommendation and editing state. |
| `{"background":{...}}` | Apply a separate vector-region visibility command; schema below. |

Colors are flat normalized BGRA quadruples, each channel in `[0,1]`: red is `[0,0,1,1]`, blue is `[1,0,0,1]`, transparent black is `[0,0,0,0]`. Do not pass RGB hex strings, byte channels, or nested palette quadruples. Direct tool commands accept optional boolean `commit` (default `true`); keep the default for replayable history. Out-of-bounds paint targets can do nothing; inspect dimensions before choosing coordinates. `--shrink-source` changes the coordinate system to the reduced image.

Observe state transitions:

- The CLI opens an editor at the beginning of a plan. Re-segmentation clears that editor and all downstream geometry. Follow it with smoothing, fitting, and `begin` if more painting is needed.
- A settings patch only changes selected controls. Explicitly run the affected stages. A palette task calculates candidates; it does not select a generated palette into the plan's selected settings.
- At plan end, outstanding pixel edits are refitted using the last committed document settings. Use explicit `finish` to apply newly selected smoothing/fitting controls to edits.
- A plan ending with committed-but-unfitted edits fails export. `commit` alone is not a completed vectorization.
- A new fitting pass resets region visibility. Finish numerical processing and pixel repairs before hiding background regions.

### Repair pixels and then remove a region

Choose coordinates from the actual image; the following coordinates are illustrative.

```json
[
  {"tool":"zap","x":8,"y":8},
  {"tool":"fill","x":18,"y":18,"color":[0,0,1,1]},
  {"action":"finish"},
  {"background":{"action":"begin"}},
  {"background":{"action":"toggle","point":[1.5,2]}},
  {"background":{"action":"finish"}}
]
```

### Apply a fixed manual palette

Supply exact colors through an edit plan or advanced batch JSON. Saved named profiles discard colors when stored. This example replaces the automatic palette with black and red, reruns the necessary stages, and produces fitted geometry:

```json
[
  {"settings":{"advanced":true,"paletteMode":1,"palette":[0,0,0,1,0,0,1,1]}},
  {"action":"process","stage":"segmentation"},
  {"action":"process","stage":"smoothing"},
  {"action":"process","stage":"fitting"}
]
```

For a batch, manual palette reuse instead requires `advanced: true, paletteMode: 0`; `paletteMode: 1` regenerates a palette at the requested `colorCount`. This is a different orchestration rule from profile replay.

## Pointer gestures

Prefer direct tools for simple deterministic repairs. Use gestures to reproduce tool selection, picking, and a pointer path.

| Gesture | Schema |
|---|---|
| Select | `{"phase":"select","tool":"pan"}`; tools: `pan`, `pencil`, `fill`, `zap`, `picker`. Selecting the currently selected tool toggles back to Pan. |
| Set color | `{"phase":"color","color":[0,0,1,1]}` |
| Pointer | `{"phase":"press","point":[8,8],"buttons":1}`; phases: `press`, `move`, `release`. |

`point` is two finite image coordinates. `buttons` is required; `button` and `modifiers` are optional and default to zero. All three are unsigned int32 bit masks. The low bit in `buttons` indicates the left button; use `1` for left-button press/drag and `0` for release. Fill/Zap act on a left press; Pencil acts on left press/move; Picker reads a pixel on release and returns to the previous tool. The CLI does not offer a stroke-width setting or GUI-only grouped undo behavior.

```json
[
  {"gesture":{"phase":"select","tool":"pencil"}},
  {"gesture":{"phase":"color","color":[0,0,0,1]}},
  {"gesture":{"phase":"press","point":[2,2],"buttons":1}},
  {"gesture":{"phase":"move","point":[8,4],"buttons":1}},
  {"gesture":{"phase":"release","point":[8,4],"buttons":0}},
  {"action":"finish"}
]
```

## Background regions

Hide fitted vector regions without repainting the segmentation. Background history is separate from pixel-edit history. Toggling the same region twice restores it.

| Background entry | Effect |
|---|---|
| `{"background":{"action":"begin"}}` | Enter background editing; requires a vector result. |
| `{"background":{"action":"toggle","point":[1.5,2]}}` | Hit-test and toggle the region at finite image coordinates. |
| `{"background":{"action":"undo"}}` / `redo` / `revert` | Operate on visibility history. |
| `{"background":{"action":"finish"}}` | End background interaction; preserve hidden regions. |
| `{"background":{"action":"gesture","events":[...]}}` | Replay a nonempty array of events. Select only `pan` or `background`; pointer schema matches above. A left press with the background tool toggles a region. Color-selection events fail. |

Do not assume the image corner is background: inspect it. Complete refitting first; otherwise a later fit or implicit closing refit can restore all regions. For hidden backgrounds exported as raster, prefer PNG when transparency is required.

## Document controls

These are complete `DocumentSettings` fields; edit-plan `settings` entries can patch a subset. Defaults below come from `defaultDocumentSettings()`, not from the automatic classifier or batch orchestration.

| Field | Accepted values / meaning | Fresh default |
|---|---|---|
| `advanced` | Boolean; activate advanced processing controls | `false` |
| `category` | `-1` unclassified, `0` photograph, `1` artwork with blending, `2` artwork without blending, `3` batch auto sentinel | `-1` |
| `quality` | `0` high, `1` medium, `2` low, `3` batch auto sentinel | `1` |
| `sensitivity` | `0` high, `1` medium, `2` low color sensitivity | `1` |
| `antiAlias` | Boolean for advanced palette analysis | `true` |
| `backgroundMode` | `-1` unset, `0` preserve, `1` white composition, `2` custom composition; batch accepts only `0`, `1`, `3` (auto). The document validator accepts signed int32, but do not invent other modes. | `-1` |
| `background` | Four finite normalized BGRA channels; composition uses this color in document modes `1` and `2` | `[0,0,0,0]` |
| `complexity` | Integer `1..12`, segmentation detail control | `5` |
| `minimumPixels` | Integer `0..2147483647`, minimum-region control | `0` |
| `artifactRejection` | `0` none, `1` moderate, `2` aggressive | `0` |
| `clusterColors` | Boolean | `true` |
| `paletteMode` | `0` two-color metadata, `1` fixed, `2` flexible/unlimited, `3` auto-detect metadata; execution depends on the workflow | `1` |
| `palette` | Flat normalized BGRA array, length divisible by 4, up to 256 colors; fixed segmentation requires nonempty colors | `[]` |
| `smoothness` | Integer `1..12` | `6` |
| `detectCorners` | Boolean | `true` |
| `curveComplexity` | Integer `1..12` | `6` |
| `smoothingAntiAlias` | Boolean for smoothing/fitting; distinct from palette `antiAlias` | `true` |

Do not run basic stages with unclassified/auto sentinels. Automatic mode replaces category, quality, palette choice, and recommended background. For explicit control, use a classified basic batch, an advanced profile, or an edit plan with staged processing. Setting `advanced: true` does not mean every control should be raised to 12.

## Tune in stages

Treat the following as comparison strategies, not guaranteed optimal presets. Keep a baseline, change one relevant control group, render candidates at the same size, and compare the actual source and vector edges.

| Observed problem or goal | Compare |
|---|---|
| Too many unwanted colors | Fixed `colorCount` for generated palettes, or an explicit BGRA palette for required brand colors. |
| Tiny speckles / fragmented regions | Larger `minimumPixels`, stronger `artifactRejection`, or lower segmentation `complexity`; check for lost legitimate details. |
| Missing small features | Smaller `minimumPixels`, less artifact rejection, or greater `complexity`; check noise and path count. |
| Wavy/jagged boundaries | Greater `smoothness`, with `smoothingAntiAlias` chosen for the source; check corners and narrow gaps. |
| Too many curve segments | Lower `curveComplexity`; check geometric error. |
| Curves miss the intended contour | Greater `curveComplexity`; inspect whether the segmentation itself needs repair first. |
| Sharp corners rounded away | Keep `detectCorners: true`; compare smoothing strength. |
| Exact local correction | Fill, Zap, or Pencil on the displayed segmentation, then `finish`. |

The source parameter tables increase smoothing regularization with `smoothness`, and decrease segmentation/fitting penalties as their complexity sliders increase. Actual visual results remain image-dependent.

Run the earliest affected stage and all downstream stages:

- Segmentation settings, selected palette, or background composition: segmentation -> smoothing -> fitting.
- `smoothness`, `detectCorners`, `smoothingAntiAlias`: smoothing -> fitting.
- Only `curveComplexity`: fitting.
- Pixel edits: `finish` (commit -> smoothing -> fitting).
- Visibility edits: no refit; export after background commands.

For document flattening to a chosen color, explicitly set both fields, for example `{"settings":{"backgroundMode":2,"background":[1,1,1,1]}}`, then rerun segmentation/smoothing/fitting. `--flatten` is an acknowledgement for non-PNG bitmap output, not a document background-color option.

## Saved profile records

Obtain a complete record with `profiles show`, or create one with Node's `defaultAdvancedProfile()`. Do not pass a partial batch settings object to `profiles save`.

```json
{
  "settings": {
    "category": -1, "quality": 1, "sensitivity": 1, "advanced": true,
    "antiAlias": true, "backgroundMode": -1, "background": [0,0,0,0],
    "complexity": 5, "minimumPixels": 0, "artifactRejection": 0,
    "clusterColors": true, "paletteMode": 1, "palette": [],
    "smoothness": 6, "detectCorners": true, "curveComplexity": 6,
    "smoothingAntiAlias": true
  },
  "colorCount": 2,
  "basicColorCount": 0,
  "paletteColorCount": 2,
  "recommendedBackgroundMode": -1
}
```

All four top-level counters must be signed int32 integers. For a fixed generated N-color advanced profile, set both `colorCount` and `paletteColorCount` to N (`2..24`) and `settings.paletteMode` to `1`. The counters are independent of `settings.palette.length`; do not derive one from the other without considering the workflow.

| Profile replay mode | `vectorize --profile` behavior |
|---|---|
| `paletteMode: 0` | Search exactly 2 colors. |
| `paletteMode: 1` | Search exactly `paletteColorCount`, or 2..12 when that counter is zero. |
| `paletteMode: 2` | Skip palette search; run flexible segmentation. |
| `paletteMode: 3` | No processing; CLI fails without output. |

Advanced replay also validates `colorCount` in `2..24`. It skips classification and forces advanced mode. Saved storage removes the palette colors and makes the background color opaque. Keep exact manual colors in edit/batch JSON instead. Selecting a saved profile mutates its saved ordering; profiles are not an image-project format.

Recent-basic replay turns advanced mode off, uses exactly 2 colors for mode 0, exactly `paletteColorCount` for mode 1 (no zero fallback), and unlimited colors for mode 2. Only indices 0..3 replay. A duplicate recent label retains the older profile. Use named advanced profiles for explicit advanced presets; do not treat recent entries as lossless snapshots of the latest settings.

## Sources

- [CLI plan dispatch and refit rules](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector-cli/src/conversion.rs)
- [Document controls and validation](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/document_controls.rs)
- [Document stage execution and edit lifetime](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/image_document.rs)
- [Direct tools](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/segmentation_editor.rs), [pointer validation](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/editor_input.rs), [background commands](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/background_editor.rs)
- [Profiles and replay](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/settings_profile.rs), [numeric control mapping](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/settings.rs), [parameter tables](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/src/parameter-data.json)
