# CLI commands and automation contract

Source baseline: `Microck/openvector` commit `36fefd1783a0d1c9300975ad33878cd3165ff48e`. Confirm the installed version and help before relying on newer options.

Contents: [Parser and streams](#parser-and-streams) · [Single image](#single-image) · [Batch](#batch) · [Batch settings](#batch-settings) · [Saved profiles](#saved-profiles) · [Recent settings](#recent-settings) · [Sources](#sources).

## Parser and streams

- Discover with `openvector --version`, `openvector --help`, and `openvector COMMAND --help`. `openvector help COMMAND` also works for the four high-level commands.
- Recognize exactly four workflow commands: `vectorize`, `batch`, `profiles`, `recent-settings`. The sixteen JSON stage commands are documented in `stages.md`.
- Use long options as `--name value` or `--name=value`. Boolean switches take no value: `--force=false` is invalid. The only operational short aliases are `-o` for `--output` and `-f` for `--force`; their availability still depends on the command. Do not combine short switches.
- Use `--` before image positionals beginning with a hyphen; prefix a literal file named `--help` with `./` because help is detected anywhere before normal parsing. Repeated value options keep the last value. Unknown options fail.
- Capture stdout and stderr separately. `vectorize` emits raw file bytes to stdout unless `--output PATH` is supplied; writing a file does not print JSON. `batch`, profile/recent commands, and non-export stage commands print pretty JSON. `export-*` emits raw bytes. Do not request a nonexistent `--json` flag.
- Diagnostics go to stderr. High-level conversion progress text appears on stderr only when it is a terminal. Normal success is exit 0; errors are exit 1. Batch cancellation is 130.
- Prefer `--output PATH` for image conversion: it protects existing files. Shell `>` truncates its destination before the CLI runs and bypasses that protection. Capture numeric exports as bytes and create the destination exclusively, or write a fresh temporary file and publish only after success.
- Treat each invocation as a fresh engine session. Batch retains one document/random stream across its queue; do not promise byte identity between batch and separate invocations.

## Single image

```sh
openvector vectorize logo.png --output logo.svg
openvector vectorize logo.png --output logo.pdf --layout cutouts
openvector vectorize logo.png --output traced.png --scale 2
openvector vectorize - --filename logo.png --output logo.svg < logo.png
```

Supply exactly one PNG, BMP, JPEG, GIF, or TIFF image, or `-` for binary stdin.

| Option | Meaning and default |
|---|---|
| `-o, --output PATH` | Destination; omitted or `-` writes stdout. Parent directory must exist. |
| `--format FORMAT` | `svg`, `eps`, `pdf`, `ai`, `dxf`, `emf`, `bmp`, `jpeg`, `png`, `tiff`; format strings are lowercased. Bitmap aliases `jpg` and `tif` also work. Explicit format overrides suffix; otherwise infer suffix, or SVG for stdout. |
| `--filename NAME` | Required for binary stdin; rejected for file input. Keep the actual source filename/extension. |
| `--edits PATH` | JSON array of edit/processing commands; see `edits-and-tuning.md`. |
| `--shrink-source` | Reduce sources above 1.6 megapixels before tracing. Default is full size; the source file remains unchanged. |
| `--scale FACTOR` | Bitmap output only; positive finite number, default 1. It scales the rendered vector result. |
| `--flatten` | Explicitly acknowledge transparency loss for non-PNG bitmap output; rejected for PNG/vector output. |
| `--layout MODE` | `stacked`, `cutouts`, `grouped-cutouts`; default `grouped-cutouts`. |
| `--thin-stroke` | Add thin vector strokes; default off. |
| `--compact` | Compact EPS operators; default off. |
| `--dxf-mode MODE` | `splines`, `sparse-lines`, `dense-lines`; default `dense-lines`. |
| `--profile NAME --profiles-file PATH` | Replay an exact saved advanced profile instead of automatic conversion. Both options are required together. |
| `--recent-file PATH` | Record eligible fitting completions in explicit recent storage. |
| `--recent-index N` | Replay visible zero-based entry from `--recent-file`; incompatible with `--profile`. |
| `-f, --force` | Replace existing output. Use only when replacement is authorized. |

All four vector export flags are rejected for bitmap output. `--compact` and `--dxf-mode` are accepted on other vector formats but only affect EPS and DXF respectively. There is no `vectorize --settings`, `--quality`, `--colors`, `--width`, `--height`, or `--dpi`; apply processing controls through edit plans/profiles and output dimensions through JSON export commands.

Conversion and serialization complete before opening the destination. Input/output identity is rejected even with `--force`, including existing aliases. Profile storage, recent storage, and output must use distinct files. A write failure can still leave an incomplete new/replacement output; check exit status and the result.

Binary stdin and JSON stdin cannot share one stream: when the image is `-`, use an actual file for `--edits`. EMF image conversion needs the current display's device measurements; use `export-emf` with explicit measurements for a headless workflow.

## Batch

```sh
mkdir -p vectors
openvector batch first.png second.jpg --format svg --output-dir vectors > batch-result.json
openvector batch first.png second.jpg --format pdf --output-dir vectors --settings batch.json
```

| Option | Meaning and default |
|---|---|
| `--output-dir DIRECTORY` | Existing output folder; default is the last admitted source file's folder. Explicitly set this for automation. |
| `--format FORMAT` | Only `svg`, `eps`, `pdf`, `ai`, `dxf`; default `ai`. |
| `--settings PATH` | JSON object of batch controls; `-` can read that JSON from stdin. |
| `--profile NAME --profiles-file PATH` | Apply saved advanced controls after `--settings`; preserve batch basic/background selections. |
| `--layout`, `--thin-stroke`, `--compact`, `--dxf-mode` | Same vector export options/defaults as single-image conversion. |
| `--overwrite DECISION` | `skip` default, `replace`, or `cancel`. Decision is consulted when preflight finds existing outputs. |

Supply image filenames explicitly. The CLI has no directory recursion, glob expansion, worker-count, per-file settings, edit-plan, shrink, or bitmap-export switch for batch. Expand file lists in the caller, quote arguments, and use separate `vectorize` calls when those features are needed.

Exact duplicate input strings are skipped with a stderr diagnostic. Same-stem outputs are disambiguated case-insensitively as `stem.ext`, `stem_1.ext`, and so on. The source extension is replaced. Do not assume input and output filenames are one-to-one without reading the summary.

Read these actual JSON fields:

```text
status: "complete" | "cancelled" | "no-files" | "empty"
converted, failed, skipped: integer counts
files: [{ filename, outputFilename, status, error? }, ...]
queue: { exportDirectory, exportFormat, processingIndex, acceptingEdits,
         queue: [{filename, selected, outputFilename, shouldProcess, buttonIndex}, ...] }
log: detailed text
```

File status is `written`, `failed-load`, `failed-save`, `skipped`, or `pending`. Cancellation can leave pending files; exclude them from successful outputs. `no-files` commonly means every output was skipped, and is still exit 0. `empty` exists in the engine schema, but the CLI rejects an empty input list.

Load/save failures are reported per file and the batch continues, returning exit 1 when any file failed. A fatal processing/configuration error can stop before a summary is printed; preserve stderr and check JSON validity. Outputs are guarded against aliases of any queued source. `replace` authorizes preflight collisions, not arbitrary outputs that appear later.

One Ctrl-C requests cancellation at a numerical checkpoint/completed task boundary, returning 130 and a summary. A second forces exit without a summary and can interrupt a write. Completed files remain. Keep exit code, summary, and actual outputs together when reporting partial completion.

## Batch settings

Basic settings are integers, not the string enums of the `settings` stage command.

| Field | Values | Default |
|---|---|---|
| `advanced` | Boolean | `false` |
| `category` | 0 photograph, 1 artwork with blending, 2 artwork without blending, 3 auto | 3 |
| `quality` | 0 high, 1 medium, 2 low, 3 auto | 3 |
| `paletteMode` | 1 fixed, 2 flexible/unlimited, 3 auto | 3 |
| `colorCount` | Basic: 0 auto or 2–12. Advanced: 2–24. | Basic 0; advanced 2 |
| `backgroundMode` | 0 preserve, 1 flatten to white, 3 auto | 1 |

Example for a fixed two-color trace while preserving transparency:

```json
{"category":2,"quality":0,"paletteMode":1,"colorCount":2,"backgroundMode":0}
```

With `advanced:true`, classification is skipped; set `paletteMode` explicitly rather than retaining the default auto sentinel. Only advanced `paletteMode:1` searches a palette, at exactly `colorCount`. Advanced `paletteMode:0` plus a normalized BGRA `palette` reuses explicit colors without generating them; this extra CLI capability is not offered in the GUI batch menu. Basic mode rejects palette mode 0. Advanced mode 2 uses flexible colors.

```json
{"advanced":true,"paletteMode":0,"colorCount":2,"backgroundMode":0,"palette":[0,0,0,1,1,1,1,1]}
```

Advanced control defaults are `sensitivity:1`, `antiAlias:true`, `complexity:5`, `minimumPixels:0`, `artifactRejection:0`, `clusterColors:true`, `smoothness:6`, `detectCorners:true`, `curveComplexity:6`, `smoothingAntiAlias:true`. Sensitivity/artifact rejection use integers 0–2; complexity, smoothness and curve complexity use 1–12; minimum pixels is nonnegative int32. See `edits-and-tuning.md` for choosing and tuning them. An explicit palette is a flat array of normalized BGRA quadruples, at most 256 colors. Unknown batch keys fail. The batch default flattens to white, unlike a general promise of alpha preservation: set `backgroundMode` deliberately.

## Saved profiles

```sh
openvector profiles list --file profiles.json
openvector profiles show --file profiles.json --name "Default Advanced Settings"
openvector profiles save --file profiles.json --name Logo --input profile.json
openvector profiles select --file profiles.json --name Logo
openvector profiles rename --file profiles.json --name Logo --new-name Artwork
openvector profiles delete --file profiles.json --name Artwork
openvector vectorize logo.png --profile Logo --profiles-file profiles.json --output logo.svg
```

Use full profile JSON for `save`, not a batch-controls object; `--input -` reads it from stdin. Use `show` as the template source and see `edits-and-tuning.md` for profile construction. `--file` is mandatory and cannot be `-`; its parent must exist. Exact names preserve case, whitespace, and Unicode.

| Operation | JSON stdout | Storage effect |
|---|---|---|
| `list` | Array of `{name, profile}` | Read only; rejects `--name`. |
| `show` | Full profile | Read only. |
| `save` | `{name, profile}` | Insert at front; `--force` permits replacing an exact name. |
| `select` | `{index, profile}` | Move selection to front and persist order. |
| `rename` | `{index, changed, replacedIndex}` | Keep source settings/position; `--force` removes a colliding destination. Empty/unchanged replacement labels do not write. |
| `delete` | `{index}` | Remove the exact entry without prompting. |

Only `save` accepts `--input`; only `rename` accepts/requires `--new-name`; only `save`/`rename` accept `--force`. Missing names fail. Storage is exactly `{"profiles":[{"name":"…","profile":{…}}]}`. A missing file starts with `Default Advanced Settings`; each invocation prepends/restores that built-in profile. The list retains at most 200 entries.

Persistence deliberately discards palette colors and makes stored background colors opaque. Saved profiles are settings recipes, not exact brand-palette storage. `vectorize --profile` persists selection after successful image load, before tracing; a later conversion failure can therefore still update profile order. Batch persists profile selection before queue execution. Fast Forward skips classification, and palette mode 3 does not process a single image. Do not assume profile selection is read only or transactional with export success.

## Recent settings

```sh
openvector vectorize logo.png --output logo.svg --recent-file recent.json
openvector recent-settings list --file recent.json
openvector recent-settings show --file recent.json --index 0
openvector vectorize next.png --output next.svg --recent-file recent.json --recent-index 0
openvector recent-settings clear --file recent.json
```

`list` returns `{label, visible, profile}` entries newest first. `show` returns one profile and requires `--index`; it can inspect the fifth stored entry. Only indices 0–3 are replayable by `vectorize`. Indices use ASCII digits only, with no sign/fraction/space. `clear` returns `{"removed":N}` and only writes when something was removed. These commands do not prompt.

Storage is exactly `{"recentBasicSettings":[PROFILE,...]}`; missing storage is empty. Five entries are retained, four visible. Eligibility requires successful fitting that did work in a single-image workflow. Automatic conversion, profile/recent replay, edit finish, explicit fitting, and replacement-source conversion can each record; cached/failed fitting and batch do not. Records can persist before a later export failure.

Labels are identity: recording an existing label moves its older stored profile first rather than replacing it with new settings. Persistence drops palette colors/makes backgrounds opaque. Recent replay turns advanced mode off, uses two/fixed/unlimited color behavior, and rejects hidden/nonprocessing entries. Fixed recent replay uses its exact stored count without a zero-count fallback.

## Sources

- [Command parser and profile/recent operations](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector-cli/src/main.rs).
- [Single-image and batch admission/execution](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector-cli/src/conversion.rs).
- [Batch naming and collisions](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/batch_queue.rs), [batch summaries](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/batch_runner.rs), [control validation](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/document_controls.rs).
- [Profile/recent persistence](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/saved_profiles.rs), [replay semantics](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/rust/crates/openvector/src/settings_profile.rs), [official usage](https://github.com/Microck/openvector/blob/36fefd1783a0d1c9300975ad33878cd3165ff48e/docs/usage.md).
