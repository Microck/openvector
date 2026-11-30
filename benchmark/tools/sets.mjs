// Builds and maintains the benchmark image sets. Every image is fetched from an openly
// licensed source, processed in the pinned Chromium (so a rebuild gives the same pixels),
// and recorded in <set>/manifest.json with its source, author, license and SHA-256.
//
//   node tools/sets.mjs collect <sources.json> <set-dir>   add every source not yet in the set
//   node tools/sets.mjs split <staging> <public> <hidden> [fraction] [seed]
//                                                          move a stratified random share to a hidden set
//   node tools/sets.mjs hashes <set-dir>                   print the sorted SHA-256 list of a set
//   node tools/sets.mjs verify <set-dir> [hash-list]       check every file against the manifest (and the list)
//
// A source entry is { id, category, from, render? }:
//   from    { pack, path }        a file of a package listed under "packs" in sources.json
//           { commons: "File:…" } a Wikimedia Commons file; author and license come from its API
//           { aic: 12345 }        an Art Institute of Chicago artwork; must be public domain (CC0)
//           { derive: "id" }      another member of the set, recompressed; it is scored against that member
//   render  { long, background, replace, format, quality }
//           SVG sources are drawn at "long" px on the long side; raster sources are only ever
//           scaled down to it. No render block keeps a raster file byte for byte.
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, extname, join } from 'node:path';
import { chromium } from 'playwright';

const UA = 'openvector-benchmark/1.0 (https://github.com/Microck/openvector; contact@micr.dev)';
// Share-alike, non-commercial and no-derivatives terms are left out on purpose: the sets hold
// resized and recompressed copies, and a permissive set is simpler to pass on.
const OPEN_LICENSE = /^(CC0|Public domain|PD\b|No restrictions|CC BY \d|MIT|ISC|Apache)/i;
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const readJson = (file) => JSON.parse(readFileSync(file, 'utf8'));
const writeJson = (file, value) => { writeFileSync(file + '.tmp', JSON.stringify(value, null, 2) + '\n'); renameSync(file + '.tmp', file); };
const text = (html) => String(html ?? '').replace(/<[^>]+>/g, '').replace(/&amp;/g, '&').replace(/\s+/g, ' ').trim();

async function fetchBytes(url, cacheDir) {
  const cached = join(cacheDir, sha256(url).slice(0, 24));
  if (existsSync(cached)) return readFileSync(cached);
  for (let attempt = 1; ; attempt++) {
    // the Art Institute of Chicago asks API clients to identify themselves in this header
    const res = await fetch(url, { headers: { 'user-agent': UA, 'AIC-User-Agent': UA } });
    if (res.ok) { const bytes = Buffer.from(await res.arrayBuffer()); writeFileSync(cached, bytes); return bytes; }
    if (attempt === 4 || ![429, 500, 502, 503].includes(res.status)) throw new Error(url + ': HTTP ' + res.status);
    await new Promise((r) => setTimeout(r, 4000 * attempt));
  }
}
const fetchJson = async (url, cacheDir) => JSON.parse((await fetchBytes(url, cacheDir)).toString('utf8'));

/** Resolves where an entry comes from: { download, page, title, author, license }. */
async function resolve(from, packs, cacheDir) {
  if (from.pack) {
    const pack = packs[from.pack];
    if (!pack) throw new Error('unknown pack ' + from.pack);
    return { download: pack.base + encodeURI(from.path), page: pack.page, title: from.path, author: pack.author, license: pack.license, licenseUrl: pack.licenseUrl };
  }
  if (from.commons) {
    const api = 'https://commons.wikimedia.org/w/api.php?action=query&format=json&prop=imageinfo&iiprop=url|extmetadata|mime|size&iiurlwidth=1280&titles=' + encodeURIComponent(from.commons);
    const info = Object.values((await fetchJson(api, cacheDir)).query.pages)[0].imageinfo?.[0];
    if (!info) throw new Error('not on Commons: ' + from.commons);
    const meta = info.extmetadata;
    // Large photographs come down as the 1280 px rendition; SVG sources and small files as they are
    const download = info.mime !== 'image/svg+xml' && info.width > 1280 ? info.thumburl : info.url;
    return { download, page: info.descriptionurl, title: from.commons.replace(/^File:/, ''), author: text(meta.Artist?.value) || 'not stated',
      license: text(meta.LicenseShortName?.value), licenseUrl: meta.LicenseUrl?.value };
  }
  if (from.aic) {
    const { data } = await fetchJson('https://api.artic.edu/api/v1/artworks/' + from.aic + '?fields=id,title,artist_display,date_display,is_public_domain,image_id', cacheDir);
    if (!data.is_public_domain) throw new Error('AIC ' + from.aic + ' is not public domain');
    return { download: 'https://www.artic.edu/iiif/2/' + data.image_id + '/full/843,/0/default.jpg', page: 'https://www.artic.edu/artworks/' + data.id,
      title: data.title + ' (' + data.date_display + ')', author: text(data.artist_display), license: 'CC0 1.0 (Art Institute of Chicago Open Access)',
      licenseUrl: 'https://creativecommons.org/publicdomain/zero/1.0/' };
  }
  throw new Error('entry has no usable "from"');
}

/** Runs in the page: draws one image and returns the encoded file as base64. */
async function draw({ base64, mime, long, background, format, quality }) {
  const img = new Image();
  img.src = 'data:' + mime + ';base64,' + base64;
  await img.decode();
  let w = img.naturalWidth, h = img.naturalHeight;
  let k = 1;
  if (long && (mime === 'image/svg+xml' || Math.max(w, h) > long)) k = long / Math.max(w, h);
  w = Math.max(1, Math.round(w * k)); h = Math.max(1, Math.round(h * k));
  const canvas = new OffscreenCanvas(w, h);
  const ctx = canvas.getContext('2d');
  ctx.imageSmoothingQuality = 'high';
  if (background || format === 'jpeg') { ctx.fillStyle = background || '#ffffff'; ctx.fillRect(0, 0, w, h); }
  ctx.drawImage(img, 0, 0, w, h);
  const blob = await canvas.convertToBlob({ type: 'image/' + (format || 'png'), quality });
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return { base64: btoa(binary), width: w, height: h };
}

/** Gives an SVG explicit pixel dimensions, so Chromium reports its real aspect ratio. */
function sizedSvg(svg) {
  const root = svg.match(/<svg\b[^>]*>/)[0];
  const box = root.match(/viewBox="([^"]+)"/)?.[1].trim().split(/[\s,]+/).map(Number);
  const num = (name) => parseFloat(root.match(new RegExp('\\s' + name + '="([\\d.]+)'))?.[1]);
  const w = box ? box[2] : num('width'), h = box ? box[3] : num('height');
  if (!(w > 0 && h > 0)) throw new Error('SVG without a viewBox or size');
  const bare = root.replace(/\s(width|height)="[^"]*"/g, '');
  return svg.replace(root, bare.replace('<svg', '<svg width="' + w + '" height="' + h + '"' + (box ? '' : ' viewBox="0 0 ' + w + ' ' + h + '"')));
}

async function collect(sourcesFile, setDir) {
  const { packs = {}, images } = readJson(sourcesFile);
  const manifestFile = join(setDir, 'manifest.json');
  const manifest = existsSync(manifestFile) ? readJson(manifestFile) : [];
  const cacheDir = join(setDir, '.cache');
  for (const dir of ['images', '.cache']) mkdirSync(join(setDir, dir), { recursive: true });
  const browser = await chromium.launch();
  const page = await browser.newPage();
  const failed = [];
  for (const entry of images) {
    if (manifest.some((m) => m.id === entry.id)) continue;
    try {
      const render = entry.render;
      let record, bytes, mime, steps = [];
      if (entry.from.derive) {
        const parent = manifest.find((m) => m.id === entry.from.derive);
        if (!parent) throw new Error('derives from ' + entry.from.derive + ', which is not in the set yet');
        bytes = readFileSync(join(setDir, parent.file));
        mime = parent.file.endsWith('.png') ? 'image/png' : 'image/jpeg';
        if (render?.format !== 'jpeg' || render.long) throw new Error('a derived image is a same-size JPEG copy: use render { format: "jpeg", quality }');
        // The harness scores the trace of this copy against the clean parent, not against its own artifacts
        record = { title: parent.title, author: parent.author, license: parent.license, licenseUrl: parent.licenseUrl, source: parent.source, download: parent.download,
          derivedFrom: parent.id, reference: parent.file };
        steps = [parent.processing, 'then'];
      } else {
        const src = await resolve(entry.from, packs, cacheDir);
        if (!OPEN_LICENSE.test(src.license)) throw new Error('license not on the allow-list: "' + src.license + '"');
        bytes = await fetchBytes(src.download, cacheDir);
        mime = { '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg' }[extname(new URL(src.download).pathname).toLowerCase()];
        if (!mime) throw new Error('unsupported source type: ' + src.download);
        record = { title: src.title, author: src.author, license: src.license, licenseUrl: src.licenseUrl, source: src.page, download: src.download };
      }
      let file, width, height;
      if (mime === 'image/svg+xml') {
        if (!render?.long) throw new Error('an SVG source needs render.long');
        let svg = bytes.toString('utf8');
        for (const [a, b] of render.replace || []) svg = svg.replaceAll(a, b);
        if (/<image\b|<text\b|@font-face|<foreignObject\b/.test(svg)) throw new Error('SVG embeds a bitmap or needs fonts');
        bytes = Buffer.from(sizedSvg(svg));
        if (render.replace) steps.push('with ' + render.replace.map(([a, b]) => a + ' replaced by ' + b).join(', '));
        steps.push('SVG drawn at ' + render.long + ' px on the long side' + (render.background ? ' over ' + render.background : ' on a transparent background'));
      } else if (render) {
        if (render.long) steps.push('scaled down to at most ' + render.long + ' px on the long side');
        if (render.background && render.format !== 'jpeg') steps.push('flattened onto ' + render.background);
      }
      if (render) {
        const out = await page.evaluate(draw, { base64: bytes.toString('base64'), mime, ...render });
        bytes = Buffer.from(out.base64, 'base64'); width = out.width; height = out.height;
        file = 'images/' + entry.id + (render.format === 'jpeg' ? '.jpg' : '.png');
        steps.push(render.format === 'jpeg' ? 'saved as JPEG at quality ' + Math.round(render.quality * 100) + (render.background ? ' over ' + render.background : ' over white') : 'saved as PNG');
        steps.push('(Chromium ' + browser.version() + ')');
      } else {
        ({ width, height } = await page.evaluate(async ({ base64, mime }) => { const i = new Image(); i.src = 'data:' + mime + ';base64,' + base64; await i.decode(); return { width: i.naturalWidth, height: i.naturalHeight }; }, { base64: bytes.toString('base64'), mime }));
        file = 'images/' + entry.id + (mime === 'image/png' ? '.png' : '.jpg');
        steps.push('file kept byte for byte');
      }
      writeFileSync(join(setDir, file), bytes);
      manifest.push({ id: entry.id, file, category: entry.category, ...record, processing: steps.join(' '), width, height, bytes: bytes.length, sha256: sha256(bytes) });
      writeJson(manifestFile, manifest);
      console.log('added ' + entry.id);
    } catch (error) { failed.push(entry.id + ': ' + error.message); console.log('FAILED ' + entry.id + ': ' + error.message); }
  }
  await browser.close();
  if (failed.length) { console.error('\n' + failed.length + ' failed:\n' + failed.join('\n')); process.exitCode = 1; }
}

// Deterministic PRNG (mulberry32), so the split can be re-derived from the seed
function random(seed) { return () => { let t = (seed += 0x6d2b79f5); t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; }; }

/** Moves a random share of every category to the hidden set. Recompressed copies follow their source image. */
function split(staging, publicDir, hiddenDir, fraction = 0.3, seed = 20261129) {
  const all = readJson(join(staging, 'manifest.json'));
  const next = random(Number(seed));
  const hidden = new Set();
  for (const category of [...new Set(all.map((m) => m.category))].sort()) {
    const own = all.filter((m) => m.category === category && !m.derivedFrom).map((m) => m.id).sort();
    for (let i = own.length - 1; i > 0; i--) { const j = Math.floor(next() * (i + 1)); [own[i], own[j]] = [own[j], own[i]]; }
    for (const id of own.slice(0, Math.round(own.length * Number(fraction)))) hidden.add(id);
  }
  for (const m of all) if (m.derivedFrom && hidden.has(m.derivedFrom)) hidden.add(m.id);
  for (const [dir, keep] of [[publicDir, (m) => !hidden.has(m.id)], [hiddenDir, (m) => hidden.has(m.id)]]) {
    const part = all.filter(keep);
    for (const m of part) {
      mkdirSync(dirname(join(dir, m.file)), { recursive: true });
      writeFileSync(join(dir, m.file), readFileSync(join(staging, m.file)));
    }
    writeJson(join(dir, 'manifest.json'), part);
    console.log(dir + ': ' + part.length + ' images');
  }
}

const [command, ...args] = process.argv.slice(2);
if (command === 'collect') await collect(...args);
else if (command === 'split') split(...args);
else if (command === 'hashes') console.log(readJson(join(args[0], 'manifest.json')).map((m) => m.sha256).sort().join('\n'));
else if (command === 'verify') {
  const manifest = readJson(join(args[0], 'manifest.json'));
  for (const m of manifest) if (sha256(readFileSync(join(args[0], m.file))) !== m.sha256) throw new Error(m.file + ' does not match its manifest hash');
  if (args[1] && readFileSync(args[1], 'utf8').trim() !== manifest.map((m) => m.sha256).sort().join('\n')) throw new Error('the set is not the one in ' + args[1]);
  console.log(manifest.length + ' images match');
}
else { console.error('usage: node tools/sets.mjs collect|split|hashes|verify … (see the top of this file)'); process.exitCode = 1; }
