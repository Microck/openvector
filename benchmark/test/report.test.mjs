import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { writeReport } from '../lib/report.mjs';

const engine = (id, set) => ({ id, name: id, set, settings: 'defaults', version: '1', imported: false });
const row = (engine, de00) => ({ image: 'lineart-a', category: 'lineart', engine, status: 'ok', de00, de00White: de00, de00Black: de00, ssim: 0.9, ssimWhite: 0.9, ssimBlack: 0.9,
  edgeF1: 0.8, edgeF1White: 0.8, edgeF1Black: 0.8, leakPct: 0, anchors: 10, bytes: 2048, seconds: 0.1 });
/** Writes a report for one line-art image traced by the given engines and returns results.md and results.csv. */
function report(engines, set = 'public') {
  const outDir = mkdtempSync(join(tmpdir(), 'ov-report-'));
  try {
    writeReport({ outDir, tile: 180, columns: { 'lineart-a': ['Source', ...engines.map((e) => e.id)] }, rows: engines.map((e, i) => row(e.id, i + 1)),
      manifest: [{ id: 'lineart-a', category: 'lineart', width: 8, height: 8, title: 'A', author: 'B', license: 'CC0 1.0', source: 'https://example.org/a' }],
      run: { date: '2026-01-01T00:00:00.000Z', commit: null, set, images: 1, setImages: 1, setDigest: 'x', only: null, baseline: 'openvector', node: 'v24', playwright: '1', chromium: '1', platform: 'linux', engines, skipped: [] } });
    return { md: readFileSync(join(outDir, 'results.md'), 'utf8'), csv: readFileSync(join(outDir, 'results.csv'), 'utf8') };
  } finally { rmSync(outDir, { recursive: true, force: true }); }
}

test('a run with only a black-and-white engine reports the subset and no color rankings', () => {
  const { md } = report([engine('potrace', 'bw')]);
  assert.match(md, /## Black and white subset\n\n\| Engine [^\n]*\n[^\n]*\n\| potrace \| 1 \| 1\.0000 /);
  for (const heading of ['All images', 'Leaders by category', 'By category', 'Quality against anchor points']) assert.ok(!md.includes('## ' + heading), heading);
});

test('a run with color engines ranks them and names the leader', () => {
  const { md } = report([engine('openvector', 'color'), engine('vtracer', 'color'), engine('potrace', 'bw')]);
  assert.match(md, /## Leaders by category\n\n[^\n]*\n[^\n]*\n\| All images \| openvector \(1\.0000\) /);
  assert.match(md, /## Head to head against openvector\n\n[^\n]*\n[^\n]*\n\| vtracer \| \+1\.0000 /);
});

test('results.csv quotes text that holds a comma, so the columns stay in place', () => {
  const [header, line] = report([engine('potrace', 'bw')], 'set,copy "2"').csv.trim().split('\n');
  assert.ok(line.startsWith('"set,copy ""2""",lineart-a,lineart,potrace,ok,1,'), line);
  assert.equal(line.replace(/"(?:[^"]|"")*"/, 'x').split(',').length, header.split(',').length);
});
