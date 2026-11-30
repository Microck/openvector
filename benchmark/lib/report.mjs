// Turns scored rows into results.csv, results.md, viewer.html and run.json.
import { writeFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { bootstrapMean, mean, median } from './metrics.mjs';

export const CATEGORIES = { logo: 'Flat logos and marks', lineart: 'Line art and engravings', illustration: 'Flat illustration', gradient: 'Gradients and shaded icons', photo: 'Photos', lowq: 'Low-quality JPEGs', small: 'Small icons (48 px or less)', transparent: 'Transparent-background art' };
const CSV = [['image', 'image'], ['category', 'category'], ['engine', 'engine'], ['status', 'status'], ['de00', 'de00'], ['de00_white', 'de00White'], ['de00_black', 'de00Black'], ['ssim', 'ssim'], ['ssim_white', 'ssimWhite'], ['ssim_black', 'ssimBlack'],
  ['edge_f1', 'edgeF1'], ['edge_f1_white', 'edgeF1White'], ['edge_f1_black', 'edgeF1Black'], ['leak_pct', 'leakPct'], ['anchors', 'anchors'], ['bytes', 'bytes'], ['trace_seconds', 'seconds']];
const fixed = (v, digits = 4) => v.toFixed(digits);
const count = (v, digits = 0) => v.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits });
const table = (head, body, align) => [`| ${head.join(' | ')} |`, `|${head.map((_, i) => (i < (align ?? 1) ? '---' : '---:')).join('|')}|`, ...body.map((r) => `| ${r.join(' | ')} |`)].join('\n');

/** Per-engine aggregates over a list of rows. Means carry a bootstrap interval over images. */
function summarize(rows) {
  const of = (key) => rows.map((r) => r[key]);
  return { n: rows.length, failed: rows.filter((r) => r.status !== 'ok').length, de00: mean(of('de00')), de00Median: median(of('de00')), de00Interval: bootstrapMean(of('de00')), de00White: mean(of('de00White')), de00Black: mean(of('de00Black')),
    ssim: mean(of('ssim')), ssimMedian: median(of('ssim')), edgeF1: mean(of('edgeF1')), edgeF1Median: median(of('edgeF1')), leakPct: mean(of('leakPct')), anchors: median(of('anchors')), kb: median(of('bytes')) / 1024 };
}
/** Engines no other engine beats on both cost (lower) and quality error (lower). */
function frontier(points) {
  return new Set(points.filter((p) => !points.some((q) => q !== p && q.cost <= p.cost && q.error <= p.error && (q.cost < p.cost || q.error < p.error))).map((p) => p.id));
}

function markdown(rows, run, manifest) {
  const name = Object.fromEntries(run.engines.map((e) => [e.id, e.name + (e.imported ? ' (imported)' : '')]));
  const color = run.engines.filter((e) => e.set === 'color').map((e) => e.id);
  const by = (engine, keep = () => true) => rows.filter((r) => r.engine === engine && keep(r));
  const ranked = (ids, keep) => ids.map((id) => ({ id, ...summarize(by(id, keep)) })).sort((a, b) => a.de00 - b.de00);
  const interval = ([low, high], digits = 4) => `[${fixed(low, digits)}, ${fixed(high, digits)}]`;
  const out = [];
  const push = (...lines) => out.push(...lines, '');

  push(`# Vectorizer benchmark results: ${run.set} set`);
  push(`${run.images} images, measured ${run.date.slice(0, 10)}. ΔE00 and leak: lower is better. SSIM and edge F1: higher is better. Every SVG is drawn at its source's own pixel size and scored twice, flattened onto white and onto black; the ΔE00, SSIM and edge F1 columns are the mean of the two. The [README](../../README.md) explains the method and the conflict of interest: OpenVector's authors maintain this benchmark.`);
  if (run.only) push(`**Partial run:** only images matching ` + '`' + run.only + '`' + ` (${run.images} of ${run.setImages}).`);

  push('## Run');
  push(`- Set: ` + '`' + run.set + '`' + `, ${run.setImages} images, digest ` + '`' + run.setDigest + '`',
    `- Renderer: Chromium ${run.chromium} (Playwright ${run.playwright}), Node ${run.node}, ${run.platform}`,
    `- Benchmark commit: ${run.commit ?? 'not recorded'}`);
  push(table(['Engine', 'Version', 'Settings', 'Images'], run.engines.map((e) => [name[e.id], e.version, e.settings, by(e.id).length]), 3));
  if (run.skipped.length) push(`**Not run:** ${run.skipped.join('; ')}.`);

  const all = ranked(color);
  const pareto = frontier(all.map((s) => ({ id: s.id, cost: s.anchors, error: s.de00 })));
  push('## All images');
  push(table(['Engine', 'n', 'Failed', 'ΔE00 mean', '95% CI', 'ΔE00 median', 'SSIM mean', 'SSIM median', 'Edge F1 mean', 'Edge F1 median', 'Leak mean', 'Anchors median', 'KB median'],
    all.map((s) => [name[s.id], s.n, s.failed, fixed(s.de00), interval(s.de00Interval), fixed(s.de00Median), fixed(s.ssim), fixed(s.ssimMedian), fixed(s.edgeF1), fixed(s.edgeF1Median), fixed(s.leakPct, 3) + '%', count(s.anchors, 1), count(s.kb, 1)])));
  push('The interval is a 95% bootstrap interval of the mean over images (10,000 resamples). An engine that fails on an image is scored there as an empty SVG.');

  if (color.includes(run.baseline)) {
    const base = Object.fromEntries(by(run.baseline).map((r) => [r.image, r]));
    push(`## Head to head against ${name[run.baseline]}`);
    push(table(['Engine', 'ΔE00 gap', '95% CI', name[run.baseline] + ' wins', 'Ties', 'Losses', 'SSIM gap', '95% CI', 'Edge F1 gap', '95% CI'], color.filter((id) => id !== run.baseline).map((id) => {
      const pairs = by(id).map((r) => [r, base[r.image]]);
      const gap = (key) => pairs.map(([other, own]) => other[key] - own[key]);
      // A win needs a gap that survives the four decimals shown; anything closer is a tie
      const sign = pairs.map(([other, own]) => Math.sign(Math.round((other.de00 - own.de00) * 1e4)));
      return [name[id], ...['de00', 'ssim', 'edgeF1'].flatMap((key, i) => [(mean(gap(key)) > 0 ? '+' : '') + fixed(mean(gap(key))), interval(bootstrapMean(gap(key))), ...(i ? [] : [1, 0, -1].map((s) => sign.filter((v) => v === s).length))])];
    })));
    push(`Each gap is the other engine minus ${name[run.baseline]}, averaged over the same images (paired). A positive ΔE00 gap, or a negative SSIM or edge F1 gap, favors ${name[run.baseline]}. When the 95% bootstrap interval includes zero, the set cannot tell the two apart on that metric. Wins, ties and losses compare ΔE00 per image at four decimals.`);
  }

  push('## By category');
  for (const [category, label] of Object.entries(CATEGORIES)) {
    const inCategory = (r) => r.category === category;
    if (!rows.some(inCategory)) continue;
    push(`### ${label}`);
    push(table(['Engine', 'n', 'ΔE00 mean', 'ΔE00 median', 'SSIM mean', 'SSIM median', 'Edge F1 mean', 'Edge F1 median', 'Leak mean', 'Anchors median'],
      ranked(color, inCategory).map((s) => [name[s.id], s.n, fixed(s.de00), fixed(s.de00Median), fixed(s.ssim), fixed(s.ssimMedian), fixed(s.edgeF1), fixed(s.edgeF1Median), fixed(s.leakPct, 3) + '%', count(s.anchors, 1)])));
  }

  const lineart = (r) => r.category === 'lineart';
  if (run.engines.some((e) => e.set === 'bw') && rows.some(lineart)) {
    push('## Black and white subset');
    push(table(['Engine', 'n', 'ΔE00 on white', 'ΔE00 on black', 'SSIM on white', 'Edge F1 on white', 'Anchors median', 'KB median'], run.engines.map((e) => ({ id: e.id, rows: by(e.id, lineart) })).map(({ id, rows: own }) => ({ id, s: summarize(own), ssim: mean(own.map((r) => r.ssimWhite)), f1: mean(own.map((r) => r.edgeF1White)) }))
      .sort((a, b) => a.s.de00White - b.s.de00White).map(({ id, s, ssim, f1 }) => [name[id], s.n, fixed(s.de00White), fixed(s.de00Black), fixed(ssim), fixed(f1), count(s.anchors, 1), count(s.kb, 1)])));
    push('The line art images, with the black-and-white engines next to the color ones. A black-and-white tracer draws ink and leaves the paper clear by design, so it is ranked on white; the black column shows what that costs on a dark page.');
  }

  const clear = new Set(manifest.filter((m) => m.category === 'transparent').map((m) => m.id));
  if (clear.size) {
    push('## White against black on transparent sources');
    push(table(['Engine', 'n', 'ΔE00 on white', 'ΔE00 on black', 'Leak mean'], ranked(color, (r) => clear.has(r.image)).map((s) => [name[s.id], s.n, fixed(s.de00White), fixed(s.de00Black), fixed(s.leakPct, 3) + '%'])));
    push('An engine that paints an opaque background behind transparent art looks fine on a page of that color and wrong on any other. The gap between the two columns is that cost.');
  }

  push('## Quality against anchor points');
  push(table(['Engine', 'Anchors median', 'KB median', 'ΔE00 mean', 'Edge F1 mean', 'On the frontier'], [...all].sort((a, b) => a.anchors - b.anchors).map((s) => [name[s.id], count(s.anchors, 1), count(s.kb, 1), fixed(s.de00), fixed(s.edgeF1), pareto.has(s.id) ? 'yes' : 'no'])));
  push('An engine is on the frontier when no other engine has both fewer anchor points and lower mean ΔE00. Fewer anchors make an SVG smaller and easier to edit, so low error bought with many times the anchors is a different trade, not a plain win. [viewer.html](viewer.html) plots this per category.');

  if (color.includes(run.baseline)) {
    const losses = by(run.baseline).map((own) => {
      const rival = rows.filter((r) => r.image === own.image && r.engine !== own.engine && color.includes(r.engine)).sort((a, b) => a.de00 - b.de00)[0];
      return rival && { own, rival, gap: own.de00 - rival.de00 };
    }).filter((l) => l && l.gap > 0).sort((a, b) => b.gap - a.gap);
    push(`## Where ${name[run.baseline]} loses`);
    push(`${name[run.baseline]} has the lowest ΔE00 on ${by(run.baseline).length - losses.length} of ${by(run.baseline).length} images. The largest gaps to the best other engine:`);
    if (losses.length) push(table(['Image', 'Category', name[run.baseline] + ' ΔE00', 'Best other', 'Its ΔE00', 'Gap'], losses.slice(0, 12).map(({ own, rival, gap }) => [own.image, own.category, fixed(own.de00), name[rival.engine], fixed(rival.de00), '+' + fixed(gap)]), 2));
  }

  const failures = rows.filter((r) => r.status !== 'ok');
  if (failures.length) { push('## Failures'); push(table(['Engine', 'Image', 'Status'], failures.map((r) => [name[r.engine], r.image, r.status]), 3)); }
  return out.join('\n');
}

/** A static page: per-category summary, a quality-against-anchors plot, and every image side by side with zoomed crops. */
function viewer(rows, run, manifest, crops, imagesPath) {
  const round = (v, digits) => +v.toFixed(digits);
  const data = { run, categories: CATEGORIES, imagesPath,
    images: manifest.map((m) => ({ id: m.id, category: m.category, file: m.file, w: m.width, h: m.height, crop: crops[m.id], title: m.title, author: m.author, license: m.license, source: m.source })),
    rows: rows.map((r) => [r.image, r.engine, r.status, round(r.de00, 4), round(r.ssim, 4), round(r.edgeF1, 4), round(r.leakPct, 3), r.anchors, r.bytes, round(r.de00White, 4), round(r.de00Black, 4)]) };
  return `<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Vectorizer benchmark: ${run.set} set</title>
<style>
  :root { color-scheme: light; font: 14px/1.45 system-ui, sans-serif; }
  body { margin: 0 auto; padding: 24px; max-width: 1800px; color: #1b1b1f; background: #fff; }
  h1 { font-size: 22px; margin: 0 0 4px; } h2 { font-size: 16px; margin: 32px 0 8px; } h3 { font-size: 14px; margin: 28px 0 2px; }
  p { margin: 4px 0 12px; max-width: 80ch; } a { color: #0b57d0; } .muted { color: #5c5f66; }
  form { display: flex; flex-wrap: wrap; gap: 8px 20px; align-items: center; margin: 16px 0; position: sticky; top: 0; background: #fff; padding: 8px 0; border-bottom: 1px solid #dcdde1; z-index: 1; }
  label { display: inline-flex; gap: 6px; align-items: center; }
  table { border-collapse: collapse; font-variant-numeric: tabular-nums; } th, td { padding: 4px 12px 4px 0; text-align: right; border-bottom: 1px solid #e6e7ea; } th:first-child, td:first-child { text-align: left; }
  .row { display: flex; gap: 10px; overflow-x: auto; padding-bottom: 6px; }
  figure { margin: 0; flex: none; width: 170px; } figcaption { font-size: 12px; font-variant-numeric: tabular-nums; }
  .box { position: relative; width: 170px; height: 170px; overflow: hidden; border: 1px solid #dcdde1; display: flex; align-items: center; justify-content: center; margin-bottom: 4px; }
  .box img { display: block; flex: none; } .crop img { position: absolute; left: 0; top: 0; max-width: none; } .pixels { image-rendering: pixelated; }
  .mark { position: absolute; border: 1px solid #e5008a; pointer-events: none; }
  .white .box { background: #fff; } .black .box { background: #000; }
  .checker .box { background: repeating-conic-gradient(#d9dbe0 0% 25%, #fff 0% 50%) 0 0 / 16px 16px; }
  svg text { font: 12px system-ui, sans-serif; }
</style>
<h1>Vectorizer benchmark: ${run.set} set</h1>
<p class="muted">${run.images} images, measured ${run.date.slice(0, 10)} in Chromium ${run.chromium}. Each image shows the whole picture and, below it, a zoomed crop of the square where the engines differ most from the source (outlined in pink). The SVGs are live: open one in a new tab to zoom further. Numbers are in <a href="results.md">results.md</a> and <a href="results.csv">results.csv</a>.</p>
<form>
  <label>Category <select id="category"></select></label>
  <label>Background <select id="background"><option value="checker">Checkerboard<option value="white">White<option value="black">Black</select></label>
  <span id="engines"></span>
</form>
<div id="summary"></div>
<div id="images"></div>
<script type="application/json" id="data">${JSON.stringify(data).replaceAll('<', '\\u003c')}</script>
<script>
const data = JSON.parse(document.getElementById('data').textContent);
const BOX = 170, $ = (id) => document.getElementById(id);
const el = (tag, props = {}, ...children) => { const node = Object.assign(document.createElement(tag), props); node.append(...children); return node; };
const engines = data.run.engines, rowOf = {};
for (const [image, engine, status, de00, ssim, f1, leak, anchors, bytes, white, black] of data.rows) rowOf[image + '/' + engine] = { status, de00, ssim, f1, leak, anchors, bytes, white, black };
const present = Object.keys(data.categories).filter((c) => data.images.some((m) => m.category === c));
for (const c of present) $('category').append(el('option', { value: c, textContent: data.categories[c] }));
for (const e of engines) $('engines').append(el('label', {}, el('input', { type: 'checkbox', checked: true, value: e.id }), e.name), ' ');
const mean = (a) => a.reduce((s, v) => s + v, 0) / a.length;
const median = (a) => { const s = [...a].sort((x, y) => x - y), m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };

function plot(points) {
  // Quality against anchors: left is leaner, down is closer to the source
  const W = 520, H = 260, pad = 44, xs = points.map((p) => Math.log10(Math.max(1, p.anchors))), ys = points.map((p) => p.de00);
  const x0 = Math.min(...xs) - 0.1, x1 = Math.max(...xs) + 0.1, y1 = Math.max(...ys) * 1.1 || 1;
  const X = (v) => pad + ((v - x0) / (x1 - x0)) * (W - pad - 90), Y = (v) => H - pad - (v / y1) * (H - pad - 12);
  const dots = points.map((p, i) => '<circle cx="' + X(xs[i]) + '" cy="' + Y(ys[i]) + '" r="4" fill="#0b57d0"/><text x="' + (X(xs[i]) + 7) + '" y="' + (Y(ys[i]) + 4) + '">' + p.name + '</text>').join('');
  const ticks = [10, 100, 1000, 10000, 100000].filter((t) => Math.log10(t) > x0 && Math.log10(t) < x1).map((t) => '<text x="' + X(Math.log10(t)) + '" y="' + (H - pad + 16) + '" text-anchor="middle">' + t.toLocaleString('en-US') + '</text>').join('');
  return '<svg width="' + W + '" height="' + H + '" role="img" aria-label="Mean delta E against median anchor points"><path d="M' + pad + ' 12V' + (H - pad) + 'H' + (W - 90) + '" fill="none" stroke="#8a8d94"/>' + dots + ticks
    + '<text x="' + pad + '" y="' + (H - 6) + '">median anchor points (log scale)</text><text x="4" y="10">mean ΔE00</text><text x="' + (pad - 6) + '" y="' + (Y(y1 / 1.1) + 4) + '" text-anchor="end">' + (y1 / 1.1).toFixed(2) + '</text><text x="' + (pad - 6) + '" y="' + (H - pad + 4) + '" text-anchor="end">0</text></svg>';
}

function render() {
  const category = $('category').value, shown = engines.filter((e) => $('engines').querySelector('[value="' + e.id + '"]').checked);
  const images = data.images.filter((m) => m.category === category);
  document.body.className = $('background').value;
  const stats = shown.map((e) => { const rows = images.map((m) => rowOf[m.id + '/' + e.id]).filter(Boolean); return rows.length && { name: e.name, n: rows.length, de00: mean(rows.map((r) => r.de00)), ssim: mean(rows.map((r) => r.ssim)), f1: mean(rows.map((r) => r.f1)), anchors: median(rows.map((r) => r.anchors)) }; }).filter(Boolean).sort((a, b) => a.de00 - b.de00);
  $('summary').innerHTML = '<h2>' + data.categories[category] + ', ' + images.length + ' images</h2><table><tr><th>Engine<th>n<th>ΔE00 mean<th>SSIM mean<th>Edge F1 mean<th>Anchors median</tr>'
    + stats.map((s) => '<tr><td>' + s.name + '<td>' + s.n + '<td>' + s.de00.toFixed(4) + '<td>' + s.ssim.toFixed(4) + '<td>' + s.f1.toFixed(4) + '<td>' + s.anchors.toLocaleString('en-US')).join('') + '</table>' + (stats.length ? plot(stats) : '');
  const list = $('images');
  list.replaceChildren();
  for (const m of images) {
    const fit = BOX / Math.max(m.w, m.h), zoom = BOX / m.crop.side;
    const panel = (title, src, caption, pixels) => {
      const whole = el('img', { src, loading: 'lazy', width: Math.round(m.w * fit), height: Math.round(m.h * fit), alt: title + ', ' + m.id, className: pixels && fit > 1 ? 'pixels' : '' });
      const crop = el('img', { src, loading: 'lazy', alt: '', className: pixels ? 'pixels' : '' });
      Object.assign(crop.style, { width: m.w * zoom + 'px', height: m.h * zoom + 'px', transform: 'translate(' + -m.crop.x * zoom + 'px,' + -m.crop.y * zoom + 'px)' });
      const mark = el('div', { className: 'mark' });
      Object.assign(mark.style, { left: (BOX - m.w * fit) / 2 + m.crop.x * fit + 'px', top: (BOX - m.h * fit) / 2 + m.crop.y * fit + 'px', width: m.crop.side * fit + 'px', height: m.crop.side * fit + 'px' });
      return el('figure', {}, el('a', { href: src, target: '_blank', className: 'box' }, whole, mark), el('div', { className: 'box crop' }, crop), el('figcaption', { innerHTML: '<b>' + title + '</b><br>' + caption }));
    };
    const row = el('div', { className: 'row' }, panel('Source', data.imagesPath + '/' + m.file, m.w + ' × ' + m.h + ' px', true));
    for (const e of shown) {
      const r = rowOf[m.id + '/' + e.id];
      if (!r) continue;
      if (r.status !== 'ok') { row.append(el('figure', {}, el('div', { className: 'box', textContent: r.status }), el('figcaption', { innerHTML: '<b>' + e.name + '</b><br>scored as an empty SVG' }))); continue; }
      const src = (e.imported ? '../../imported/' + e.id + '/' + data.run.set : 'svg/' + e.id) + '/' + m.id + '.svg';
      row.append(panel(e.name, src, 'ΔE00 ' + r.de00.toFixed(4) + ' · SSIM ' + r.ssim.toFixed(4) + '<br>F1 ' + r.f1.toFixed(4) + ' · ' + r.anchors.toLocaleString('en-US') + ' anchors'));
    }
    list.append(el('h3', { textContent: m.id }), el('p', { className: 'muted', innerHTML: m.title + ', ' + m.author + ', ' + m.license + ' (<a href="' + m.source + '">source</a>)' }), row);
  }
}
document.querySelector('form').addEventListener('change', render);
render();
</script>
</html>
`;
}

export function writeReport({ outDir, setDir, manifest, rows, crops, run }) {
  const number = (v) => (typeof v === 'number' && !Number.isInteger(v) ? v.toFixed(6) : v ?? '');
  writeFileSync(join(outDir, 'run.json'), JSON.stringify(run, null, 2) + '\n');
  writeFileSync(join(outDir, 'results.csv'), ['set,' + CSV.map(([column]) => column).join(','), ...rows.map((r) => run.set + ',' + CSV.map(([, key]) => number(r[key])).join(','))].join('\n') + '\n');
  writeFileSync(join(outDir, 'results.md'), markdown(rows, run, manifest));
  writeFileSync(join(outDir, 'viewer.html'), viewer(rows, run, manifest, crops, relative(outDir, setDir).replaceAll('\\', '/')));
}
