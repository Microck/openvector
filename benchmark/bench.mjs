#!/usr/bin/env node
// Runs the benchmark: traces every image of a set with every engine, renders the SVGs in the
// pinned headless Chromium, scores them (lib/metrics.mjs) and writes the report (lib/report.mjs).
//
//   node bench.mjs                          the public set, into results/public/
//   node bench.mjs --set <dir> --out <dir>  another set, for example the hidden one
//   node bench.mjs --only 'logo-|photo-'    only images whose id matches
//   node bench.mjs --engines vtracer,potrace
//   node bench.mjs --fresh                  trace again instead of reusing <out>/svg/
//
// Traced SVGs are kept in <out>/svg/<engine>/<image>.svg and reused while the image, the engine
// version and its settings stay the same, so a stopped run resumes.
// They are not committed (the public set's come to several hundred MB); the viewer shows
// tiles drawn from them, in <out>/tiles/.
// SVGs from tools that cannot be scripted go in imported/<engine>/<set name>/<image>.svg with
// an imported/<engine>/engine.json; they are scored like the rest (see README.md).
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { arch, platform, release, tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import jpeg from 'jpeg-js';
import { chromium } from 'playwright';
import { PNG } from 'pngjs';
import { compare, countAnchors, prepare } from './lib/metrics.mjs';
import { writeReport } from './lib/report.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const { values: opts } = parseArgs({ options: { set: { type: 'string', default: join(here, 'sets/public') }, out: { type: 'string' }, only: { type: 'string' }, engines: { type: 'string' }, baseline: { type: 'string', default: 'openvector' }, fresh: { type: 'boolean', default: false } } });
const setDir = resolve(opts.set), setName = basename(setDir), outDir = resolve(opts.out ?? join(here, 'results', setName));
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const readJson = (file) => JSON.parse(readFileSync(file, 'utf8'));
const TIMEOUT_MS = 300_000; // per trace; a slower engine counts as failed on that image

// ---- the set -------------------------------------------------------------------------------
const fullManifest = readJson(join(setDir, 'manifest.json'));
for (const m of fullManifest) if (sha256(readFileSync(join(setDir, m.file))) !== m.sha256) throw new Error(m.file + ' does not match the hash in its manifest');
// One digest names the exact set a result was measured on. It is the SHA-256 of the sorted hash
// list, so for the hidden set it equals the SHA-256 of the committed sets/hidden.sha256.
const setDigest = sha256(fullManifest.map((m) => m.sha256).sort().join('\n') + '\n');
const manifest = opts.only ? fullManifest.filter((m) => new RegExp(opts.only).test(m.id)) : fullManifest;
if (!manifest.length) throw new Error('no images to run');

// ---- engines -------------------------------------------------------------------------------
const engines = [], skipped = [];
for (const file of readdirSync(join(here, 'engines')).filter((f) => f.endsWith('.mjs')).sort()) {
  for (const engine of [(await import(pathToFileURL(join(here, 'engines', file)).href)).default].flat()) {
    if (opts.engines && !opts.engines.split(',').includes(engine.id)) continue;
    const version = engine.version();
    if (version) engines.push({ ...engine, version, build: engine.build?.() }); else skipped.push(engine.id + ': not installed');
  }
}
const importedRoot = join(here, 'imported');
for (const id of existsSync(importedRoot) ? readdirSync(importedRoot).sort() : []) {
  if (!existsSync(join(importedRoot, id, setName)) || (opts.engines && !opts.engines.split(',').includes(id))) continue;
  const meta = readJson(join(importedRoot, id, 'engine.json'));
  engines.push({ id, set: 'color', version: 'imported', ...meta, imported: join(importedRoot, id, setName) });
}

/** Decodes a PNG or JPEG file to 8-bit RGBA, the pixels every in-process engine is given. */
function decode(file) {
  const bytes = readFileSync(file);
  if (file.endsWith('.png')) { const png = PNG.sync.read(bytes); return { width: png.width, height: png.height, rgba: new Uint8Array(png.data) }; }
  const { width, height, data } = jpeg.decode(bytes, { useTArray: true, formatAsRGBA: true, maxMemoryUsageInMB: 1024 });
  return { width, height, rgba: data };
}
/** The image flattened onto white as binary PPM, or PBM with pixels darker than half gray as ink. */
function pnm({ width, height, rgba }, bitmap) {
  const rowBytes = bitmap ? Math.ceil(width / 8) : width * 3, body = Buffer.alloc(rowBytes * height);
  for (let y = 0, p = 0; y < height; y++) for (let x = 0; x < width; x++, p++) {
    const a = rgba[p * 4 + 3] / 255, c = [0, 1, 2].map((k) => Math.round(rgba[p * 4 + k] * a + 255 * (1 - a)));
    if (!bitmap) body.set(c, p * 3);
    else if (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2] < 127.5) body[y * rowBytes + (x >> 3)] |= 0x80 >> (x & 7);
  }
  return Buffer.concat([Buffer.from((bitmap ? 'P4' : 'P6') + '\n' + width + ' ' + height + '\n' + (bitmap ? '' : '255\n')), body]);
}

// ---- trace ---------------------------------------------------------------------------------
const scratch = mkdtempSync(join(tmpdir(), 'ov-bench-'));
const tracesFile = join(outDir, 'traces.json');
mkdirSync(outDir, { recursive: true });
const traces = existsSync(tracesFile) ? readJson(tracesFile) : {}; // "engine/image" -> { from, seconds, error? }
const runsOn = (engine, m) => engine.set === 'color' || m.category === 'lineart';
const svgPath = (engine, m) => (engine.imported ? join(engine.imported, m.id + '.svg') : join(outDir, 'svg', engine.id, m.id + '.svg'));
for (const m of manifest) {
  let image;
  for (const engine of engines) {
    const key = engine.id + '/' + m.id;
    if (engine.imported || !runsOn(engine, m)) continue;
    // What a cached trace was made from. A trace of other input bytes or by another engine
    // build is traced again: reusing it would score the old SVG under the new version's name.
    const from = { input: m.sha256, version: engine.version, settings: engine.settings, build: engine.build };
    const cached = traces[key];
    if (!opts.fresh && cached && JSON.stringify(cached.from) === JSON.stringify(from) && (cached.error || existsSync(svgPath(engine, m)))) continue;
    rmSync(svgPath(engine, m), { force: true }); // so a failed retrace is not scored with the SVG it replaces
    const decoded = (image ??= decode(join(setDir, m.file)));
    const started = performance.now();
    try {
      const svg = await engine.trace({ ...decoded, id: m.id, file: join(setDir, m.file), scratch, timeout: TIMEOUT_MS, ppm: () => pnm(decoded, false), pbm: () => pnm(decoded, true) });
      mkdirSync(dirname(svgPath(engine, m)), { recursive: true });
      writeFileSync(svgPath(engine, m), svg);
      traces[key] = { from, seconds: +((performance.now() - started) / 1000).toFixed(3) };
    } catch (error) {
      traces[key] = { from, seconds: +((performance.now() - started) / 1000).toFixed(3), error: String(error.message).split('\n')[0].slice(0, 200) };
      console.log('  ' + key + ' failed: ' + traces[key].error);
    }
    writeFileSync(tracesFile, JSON.stringify(traces, null, 1));
  }
  console.log('traced ' + m.id);
}
rmSync(scratch, { recursive: true, force: true });

// ---- render in Chromium and score ----------------------------------------------------------
/**
 * Runs in the page. Draws an encoded image or an SVG string on a width x height canvas and
 * returns its RGBA as base64, or null for an SVG that does not load. The decoded picture is
 * kept in the page (null when there is none) for sheet() to draw the viewer tiles from.
 */
async function rasterize({ base64, mime, svg, width, height }) {
  let source;
  const kept = (globalThis.kept ??= []);
  kept.push(null);
  if (svg !== undefined) {
    // SVGs with a size but no viewBox (AutoTrace, ImageTracer.js) get one, so they scale
    if (!/viewBox\s*=/.test(svg)) {
      const w = svg.match(/<svg[^>]*\swidth=["']([\d.]+)/), h = svg.match(/<svg[^>]*\sheight=["']([\d.]+)/);
      if (w && h) svg = svg.replace('<svg', '<svg viewBox="0 0 ' + w[1] + ' ' + h[1] + '"');
    }
    const url = URL.createObjectURL(new Blob([svg], { type: 'image/svg+xml' }));
    source = new Image();
    source.src = url;
    try { await source.decode(); } catch { return null; } finally { URL.revokeObjectURL(url); }
  } else if (base64) {
    // Embedded color profiles are ignored: the engines read raw pixel values, so the reference does too
    const bytes = Uint8Array.from(atob(base64), (c) => c.charCodeAt(0));
    source = await createImageBitmap(new Blob([bytes], { type: mime }), { colorSpaceConversion: 'none' });
    if (source.width !== width || source.height !== height) throw new Error('decoded size ' + source.width + 'x' + source.height + ' is not the manifest size');
  } else return null; // no SVG to draw: an empty tile
  kept[kept.length - 1] = source;
  const ctx = new OffscreenCanvas(width, height).getContext('2d', { willReadFrequently: true });
  ctx.imageSmoothingQuality = 'high';
  ctx.drawImage(source, 0, 0, width, height);
  const { data } = ctx.getImageData(0, 0, width, height);
  let binary = '';
  for (let i = 0; i < data.length; i += 0x8000) binary += String.fromCharCode(...data.subarray(i, i + 0x8000));
  return btoa(binary);
}

/**
 * Runs in the page. Draws every picture kept since the last call as one WebP sheet for the
 * viewer: a column per picture, the whole image on top and the zoomed crop below it. The sheet
 * keeps transparency, so the viewer can put any background behind it.
 */
async function sheet({ width, height, crop, tile, rasters }) {
  const kept = globalThis.kept;
  globalThis.kept = [];
  const canvas = new OffscreenCanvas(tile * kept.length, tile * 2), ctx = canvas.getContext('2d');
  ctx.imageSmoothingQuality = 'high';
  const fit = tile / Math.max(width, height), zoom = tile / crop.side;
  kept.forEach((source, i) => {
    if (!source) return;
    const w = width * fit, h = height * fit, x = i * tile + (tile - w) / 2, y = (tile - h) / 2;
    ctx.save();
    // Source bitmaps keep their pixels when enlarged; SVGs are redrawn as vectors at the zoom
    ctx.imageSmoothingEnabled = !(i < rasters && fit > 1);
    ctx.drawImage(source, x, y, w, h);
    ctx.strokeStyle = '#e5008a';
    ctx.strokeRect(Math.round(x + crop.x * fit) + 0.5, Math.round(y + crop.y * fit) + 0.5, Math.round(crop.side * fit), Math.round(crop.side * fit));
    ctx.beginPath();
    ctx.rect(i * tile, tile, tile, tile);
    ctx.clip();
    ctx.imageSmoothingEnabled = i >= rasters;
    ctx.drawImage(source, i * tile - crop.x * zoom, tile - crop.y * zoom, width * zoom, height * zoom);
    ctx.restore();
  });
  const bytes = new Uint8Array(await (await canvas.convertToBlob({ type: 'image/webp', quality: 0.78 })).arrayBuffer());
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

const TILE = 180;
mkdirSync(join(outDir, 'tiles'), { recursive: true });
const browser = await chromium.launch();
const page = await browser.newPage();
const pixels = async (job, width, height) => { const b64 = await page.evaluate(rasterize, { ...job, width, height }); return b64 === null ? null : new Uint8Array(Buffer.from(b64, 'base64')); };
const rows = [], crops = {}, columns = {}; // columns: what each tile column of an image's sheet shows
const encoded = (file) => ({ base64: readFileSync(join(setDir, file)).toString('base64'), mime: file.endsWith('.png') ? 'image/png' : 'image/jpeg' });
for (const m of manifest) {
  // A recompressed copy is scored against the clean image it was made from, flattened onto
  // white as the JPEG was, so reproducing compression artifacts counts as error. The viewer
  // shows both: what the engines were given, and what they are scored against.
  columns[m.id] = m.reference ? ['Input', 'Reference'] : ['Source'];
  if (m.reference) await pixels(encoded(m.file), m.width, m.height);
  const refRgba = await pixels(encoded(m.reference ?? m.file), m.width, m.height);
  if (m.reference) for (let i = 0; i < refRgba.length; i += 4) { const a = refRgba[i + 3] / 255; for (let k = 0; k < 3; k++) refRgba[i + k] = Math.round(refRgba[i + k] * a + 255 * (1 - a)); refRgba[i + 3] = 255; }
  const ref = prepare(refRgba, m.width, m.height);
  const total = new Float32Array(m.width * m.height);
  for (const engine of engines) {
    if (!runsOn(engine, m)) continue;
    const trace = traces[engine.id + '/' + m.id] ?? {};
    const svg = !trace.error && existsSync(svgPath(engine, m)) ? readFileSync(svgPath(engine, m), 'utf8') : null;
    // An SVG that is missing, does not parse or embeds a bitmap is scored as an empty image:
    // dropping the row instead would reward an engine for failing on hard inputs.
    let status = 'ok', rendered = null;
    if (svg === null) status = trace.error ? 'failed' : 'missing';
    else if (/<(?:\w+:)?image\b/i.test(svg)) status = 'embeds a bitmap';
    else if (!(rendered = await pixels({ svg }, m.width, m.height))) status = 'invalid SVG';
    if (svg === null || status === 'embeds a bitmap') await pixels({}, m.width, m.height); // keeps the sheet's columns aligned
    columns[m.id].push(engine.id);
    const score = compare(ref, prepare(rendered ?? new Uint8Array(m.width * m.height * 4), m.width, m.height));
    if (engine.set === 'color') for (let i = 0; i < total.length; i++) total[i] += score.error[i];
    delete score.error;
    rows.push({ image: m.id, category: m.category, engine: engine.id, status, ...score, anchors: svg ? countAnchors(svg) : 0, bytes: svg ? Buffer.byteLength(svg) : 0, seconds: trace.seconds ?? null });
  }
  // The crop the viewer zooms into: the square where the color engines differ most from the source
  const side = Math.min(m.width, m.height, Math.max(12, Math.round(Math.max(m.width, m.height) / 5)));
  let best = -1;
  for (let y = 0; y + side <= m.height; y += 2) for (let x = 0; x + side <= m.width; x += 2) {
    let sum = 0;
    for (let yy = y; yy < y + side; yy += 2) for (let xx = x; xx < x + side; xx += 2) sum += total[yy * m.width + xx];
    if (sum > best) { best = sum; crops[m.id] = { x, y, side }; }
  }
  writeFileSync(join(outDir, 'tiles', m.id + '.webp'), Buffer.from(await page.evaluate(sheet, { width: m.width, height: m.height, crop: crops[m.id], tile: TILE, rasters: m.reference ? 2 : 1 }), 'base64'));
  console.log('scored ' + m.id);
}
const chromiumVersion = browser.version();
await browser.close();

// ---- report --------------------------------------------------------------------------------
const git = (args) => { try { return execFileSync('git', args, { cwd: here, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim(); } catch { return null; } };
const run = {
  date: new Date().toISOString(), commit: process.env.BENCH_COMMIT || git(['rev-parse', 'HEAD']), set: setName, images: manifest.length, setImages: fullManifest.length, setDigest, only: opts.only ?? null, baseline: opts.baseline,
  node: process.version, playwright: require('playwright/package.json').version, chromium: chromiumVersion, platform: platform() + ' ' + release() + ' ' + arch(),
  engines: engines.map(({ id, name, set, settings, version, imported, terms }) => ({ id, name, set, settings, version, imported: Boolean(imported), terms })), skipped,
};
writeReport({ outDir, manifest, rows, columns, tile: TILE, run });
console.log('\nwrote ' + outDir + '/{results.md,results.csv,viewer.html,run.json,tiles/}' + (skipped.length ? '\nskipped: ' + skipped.join('; ') : ''));
