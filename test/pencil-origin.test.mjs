import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync, mkdtempSync, rmSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const require = createRequire(import.meta.url);
const native = process.env.OPENVECTOR_NODE_BINARY
  ? require(process.env.OPENVECTOR_NODE_BINARY)
  : await import('../npm/index.mjs');

// Track absolute subpath starts even when the SVG uses relative coordinates
// or omits repeated commands between the moves.
function startsAtOrigin(path) {
  const tokens = path.match(/[a-z]|-?\d+(?:\.\d+)?/gi);
  let x = 0, y = 0, startX = 0, startY = 0, op;
  for (let i = 0; i < tokens.length;) {
    if (/^[a-z]$/i.test(tokens[i])) op = tokens[i++];
    const type = op.toUpperCase(), relative = op !== type;
    if (type === 'Z') { x = startX; y = startY; continue; }
    const count = {M:2, L:2, H:1, V:1, C:6}[type];
    assert.ok(count && i + count <= tokens.length, 'complete SVG command');
    const end = i + count;
    if (type !== 'V') x = Number(tokens[end - (type === 'H' ? 1 : 2)]) + (relative ? x : 0);
    if (type !== 'H') y = Number(tokens[end - 1]) + (relative ? y : 0);
    if (type === 'M') {
      if (x === 0 && y === 0) return true;
      startX = x; startY = y;
      op = relative ? 'l' : 'L';
    }
    i = end;
  }
  return false;
}

test('detects absolute and relative subpath starts at the origin', () => {
  assert.ok(startsAtOrigin('M0 0H200Z'));
  assert.ok(startsAtOrigin('M5 5H10m-10-5Z'));
  assert.equal(startsAtOrigin('M5 5H10m0 0Z'), false);
});

test('short Pencil crossing stays away from origin through SVG export', () => {
  const rows = gunzipSync(readFileSync(new URL('./fixtures/bitmap-scenes-reference.ndjson.gz', import.meta.url)))
    .toString().trim().split('\n').map(JSON.parse);
  const scene = rows.find(row => row.id === 'opaque-four-plugins');
  const document = new native.CoreSession().createDocument();
  document.setSource(Buffer.from(scene.sourceBytes, 'base64'), scene.sourceFilename);
  const { settings } = document.runAutomatic({ extension: '.bmp' });
  document.beginEditing();
  const before = document.editing();
  const x = Math.floor(before.width / 2), y = Math.floor(before.height / 2);
  assert.ok(x >= 2 && y >= 2 && x + 3 < before.width);
  const color = [0.8, 0.1, 0.9, 1];
  document.edit({ tool: 'pencil', from: [x - 0.2, y + 0.1], to: [x + 0.1, y + 0.1], color });
  document.edit({ tool: 'pencil', from: [x + 0.1, y + 0.1], to: [x + 3.1, y + 0.1], color });
  const edited = document.editing();
  assert.deepEqual(Array.from(edited.bgra.subarray(0, 4)), Array.from(before.bgra.subarray(0, 4)));
  const offset = (y * before.width + x) * 4;
  const painted = Array.from(edited.bgra.subarray(offset, offset + 4));
  assert.notDeepEqual(painted, Array.from(before.bgra.subarray(offset, offset + 4)));
  document.finishEditing(settings);
  const directory = mkdtempSync(join(tmpdir(), 'openvector-pencil-'));
  try {
    const filename = join(directory, 'result.svg');
    const result = document.saveVector(filename, { layout: 'stacked' });
    assert.equal(result.status, 0);
    const svg = readFileSync(filename, 'utf8');
    const hex = [painted[2], painted[1], painted[0]].map(value => value.toString(16).padStart(2, '0')).join('');
    const paths = [...svg.matchAll(new RegExp('<path fill="#' + hex + '"[^>]*>', 'gi'))];
    assert.ok(paths.length > 0, 'edited color should survive export');
    for (const [path] of paths) assert.equal(startsAtOrigin(path.match(/ d="([^"]+)"/)[1]), false);
  } finally { rmSync(directory, { recursive: true, force: true }); }
});
