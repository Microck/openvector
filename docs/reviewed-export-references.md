# Reviewed export references

The core and CLI fresh export suites use reviewed OpenVector output for the BMP, PNG and SVG files listed in its reference table. Each entry pins the SHA-256 of the entire exported file. The original application captures remain available for comparison.

Each replacement was rendered beside the source and v0.1.7 at native size and 4× on white and black. On the 37×31 islands, the release clipped the two rounded shapes. On the 17×19 cutouts, the release narrowed both openings into slivers. The reviewed outputs preserve the rounded shapes and the openings. Other accepted cases retain the same visible geometry or improve the checker edges, curved bands and small lettering.

The table identifies each input and export filename separately because the bitmap, single-image SVG and batch SVG workflows can produce different results. The test continues to compare the original bytes for every unlisted file.

The automatic-state tests also use reviewed contour and fitted geometry for 15 public inputs. One three-row diagonal changes shape ownership and therefore its output chains. The original per-field checks still run for settings, progress, random state, palette, segmentation, source pixels and smoothing metadata for those 15 inputs.

[Reviewed per-field and file digests](../rust/crates/openvector/tests/reviewed-references.json)

The CLI batch test and core exporter share digests for the same files. Separate digests pin the low-level and application single-image saves of the 192×128 alpha rings.

Six automatic document sessions, five batch sessions and the two 3600×2400 sizing runs use reviewed contour or fitting digests. The batch sessions also pin the complete SVG. The tests hash the compact JSON for each changed geometry field and keep the original comparisons for every other field.

The reviewed texture and alpha sessions also pin each smoothing repair count. The observers still check returned-state ownership, valid progress, and whether an unfitted document can export.

The BMP, GIF and TIFF replays cover 14 encoded inputs. They produce three distinct pairs of release and candidate drawings: opaque colored rectangles, transparent colored rectangles and monochrome rectangles. All retain the straight sides on both mattes. Three edited refits and one pre-refit alpha session also use reviewed geometry. Their paint, undo, redo and pixel checks still run.

Across the six low-level segmentation corpora, 20 supplied-palette cases changed. Each reviewed label map reconstructs every source pixel over white and black. In the full fitting corpus, 76 of 2,712 geometries changed. The reviewed fits retain short loops that collapsed to points or dashes in the original. The remaining cases still compare to the original captures.

The classification replay retains four distinct reviewed fits across its 380 steps. The fixture and step identify each reviewed snapshot. Other steps still compare against their original fit. All four render the same four color fields with the shared junction in the same place.

The blended zap now expects the transparent border of the original 32×32 PNG throughout paint, undo, redo, and refit. The historical capture applied a white matte. Keeping all 240 transparent border pixels is an intended improvement. The reviewed application SVG has a white interior and a two-pixel transparent border. An opaque control made by compositing the input over white before import produced opaque white at every output pixel at 32×32 and 128×128 after the same edit.
