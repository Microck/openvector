import test from 'node:test';
import assert from 'node:assert/strict';
import { bootstrapMean, compare, countAnchors, deltaE00, edgeF1, mean, median, prepare, srgbToLab, ssim } from '../lib/metrics.mjs';

// Sharma, Wu and Dalal (2005), "The CIEDE2000 Color-Difference Formula", Table 1: L1 a1 b1 L2 a2 b2 dE00
const SHARMA = [
  [50, 2.6772, -79.7751, 50, 0, -82.7485, 2.0425], [50, 3.1571, -77.2803, 50, 0, -82.7485, 2.8615], [50, 2.8361, -74.02, 50, 0, -82.7485, 3.4412],
  [50, -1.3802, -84.2814, 50, 0, -82.7485, 1], [50, -1.1848, -84.8006, 50, 0, -82.7485, 1], [50, -0.9009, -85.5211, 50, 0, -82.7485, 1],
  [50, 0, 0, 50, -1, 2, 2.3669], [50, -1, 2, 50, 0, 0, 2.3669], [50, 2.49, -0.001, 50, -2.49, 0.0009, 7.1792], [50, 2.49, -0.001, 50, -2.49, 0.001, 7.1792],
  [50, 2.49, -0.001, 50, -2.49, 0.0011, 7.2195], [50, 2.49, -0.001, 50, -2.49, 0.0012, 7.2195], [50, -0.001, 2.49, 50, 0.0009, -2.49, 4.8045],
  [50, -0.001, 2.49, 50, 0.001, -2.49, 4.8045], [50, -0.001, 2.49, 50, 0.0011, -2.49, 4.7461], [50, 2.5, 0, 50, 0, -2.5, 4.3065],
  [50, 2.5, 0, 73, 25, -18, 27.1492], [50, 2.5, 0, 61, -5, 29, 22.8977], [50, 2.5, 0, 56, -27, -3, 31.903], [50, 2.5, 0, 58, 24, 15, 19.4535],
  [50, 2.5, 0, 50, 3.1736, 0.5854, 1], [50, 2.5, 0, 50, 3.2972, 0, 1], [50, 2.5, 0, 50, 1.8634, 0.5757, 1], [50, 2.5, 0, 50, 3.2592, 0.335, 1],
  [60.2574, -34.0099, 36.2677, 60.4626, -34.1751, 39.4387, 1.2644], [63.0109, -31.0961, -5.8663, 62.8187, -29.7946, -4.0864, 1.263],
  [61.2901, 3.7196, -5.3901, 61.4292, 2.248, -4.962, 1.8731], [35.0831, -44.1164, 3.7933, 35.0232, -40.0716, 1.5901, 1.8645],
  [22.7233, 20.0904, -46.694, 23.0331, 14.973, -42.5619, 2.0373], [36.4612, 47.858, 18.3852, 36.2715, 50.5065, 21.2231, 1.4146],
  [90.8027, -2.0831, 1.441, 91.1528, -1.6435, 0.0447, 1.4441], [90.9257, -0.5406, -0.9208, 88.6381, -0.8985, -0.7239, 1.5381],
  [6.7747, -0.2908, -2.4247, 5.8714, -0.0985, -2.2286, 0.6377], [2.0776, 0.0795, -1.135, 0.9033, -0.0636, -0.5514, 0.9082],
];
const close = (actual, expected, tolerance) => assert.ok(Math.abs(actual - expected) <= tolerance, actual + ' is not within ' + tolerance + ' of ' + expected);

test('deltaE00 matches the 34 published CIEDE2000 reference pairs', () => {
  for (const [L1, a1, b1, L2, a2, b2, expected] of SHARMA) {
    close(deltaE00(L1, a1, b1, L2, a2, b2), expected, 0.00006);
    close(deltaE00(L2, a2, b2, L1, a1, b1), expected, 0.00006);
  }
});

test('srgbToLab maps the sRGB corners to their D65 Lab values', () => {
  const lab = (rgb, expected) => srgbToLab(...rgb).forEach((v, i) => close(v, expected[i], 0.05));
  lab([255, 255, 255], [100, 0, 0]);
  lab([0, 0, 0], [0, 0, 0]);
  lab([255, 0, 0], [53.24, 80.09, 67.2]);
  lab([0, 0, 255], [32.3, 79.19, -107.86]);
});

test('ssim is 1 for identical planes and follows the formula for two flat planes', () => {
  const a = new Float32Array(16 * 12).fill(100), b = new Float32Array(16 * 12).fill(120);
  assert.equal(ssim(a, a, 16, 12), 1);
  // No variance on either side, so only the luminance term is left
  close(ssim(a, b, 16, 12), (2 * 100 * 120 + 6.5025) / (100 ** 2 + 120 ** 2 + 6.5025), 1e-9);
});

// A w x h opaque image, black left of column "edge" and white from it on
function step(width, height, edge, alpha = 255) {
  const rgba = new Uint8Array(width * height * 4);
  for (let p = 0; p < width * height; p++) rgba.set([p % width < edge ? 0 : 255, p % width < edge ? 0 : 255, p % width < edge ? 0 : 255, alpha], p * 4);
  return prepare(rgba, width, height);
}
const solid = (width, height, r, g, b, a) => prepare(Uint8Array.from({ length: width * height * 4 }, (_, i) => [r, g, b, a][i % 4]), width, height);

test('edgeF1 forgives a one pixel shift and nothing more', () => {
  const f1 = (a, b) => edgeF1(a.over(255).edges, b.over(255).edges, a.width, a.height);
  assert.equal(f1(step(24, 8, 10), step(24, 8, 10)), 1);
  assert.equal(f1(step(24, 8, 10), step(24, 8, 11)), 1);
  assert.equal(f1(step(24, 8, 10), step(24, 8, 16)), 0);
  assert.equal(f1(step(24, 8, 10), solid(24, 8, 255, 255, 255, 255)), 0);
  assert.equal(f1(solid(24, 8, 9, 9, 9, 255), solid(24, 8, 255, 255, 255, 255)), 1);
});

test('compare scores an exact copy as perfect on both backgrounds', () => {
  const score = compare(step(16, 16, 8), step(16, 16, 8));
  assert.deepEqual([score.de00, score.ssim, score.edgeF1, score.leakPct], [0, 1, 1, 0]);
});

test('compare exposes a white fill on a transparent source only over black', () => {
  const score = compare(solid(16, 16, 0, 0, 0, 0), solid(16, 16, 255, 255, 255, 255));
  assert.equal(score.de00White, 0);
  close(score.de00Black, 100, 1e-6);
  close(score.de00, 50, 1e-6);
  assert.equal(score.leakPct, 0);
});

test('compare counts opaque source pixels the SVG leaves see-through as leak', () => {
  const half = step(16, 16, 8);
  const out = prepare(half.rgba.map((v, i) => (i % 4 === 3 && (i >> 2) % 16 < 4 ? 0 : v)), 16, 16);
  assert.equal(compare(half, out).leakPct, 25);
});

test('countAnchors counts the points of paths, polygons and polylines', () => {
  assert.equal(countAnchors('<path d="M0 0L10 0L10 10Z"/>'), 3);
  assert.equal(countAnchors('<path d="M0 0C1 1 2 2 3 3 4 4 5 5 6 6z"/>'), 3);
  // four anchors in the first subpath, then a moveto with two implicit linetos
  assert.equal(countAnchors("<path d='M0,0h5v5H0zm8 8 2 2 1e1-.5'/>"), 7);
  assert.equal(countAnchors('<polygon points="0,0 1,1 2,0"/><polyline points="0 0 4 4"/>'), 5);
  assert.equal(countAnchors('<rect width="4" height="4"/>'), 0);
});

test('bootstrapMean is repeatable, brackets the mean and collapses for constant data', () => {
  const values = [0.2, 0.4, 0.4, 0.9, 1.3, 2.2, 0.1, 0.7];
  const [low, high] = bootstrapMean(values);
  assert.deepEqual(bootstrapMean(values), [low, high]);
  assert.ok(low < mean(values) && mean(values) < high);
  assert.deepEqual(bootstrapMean([3, 3, 3]), [3, 3]);
  assert.equal(median([4, 1, 3, 2]), 2.5);
});

test('compare weighs the crop map alike whether or not the SVG has see-through pixels', () => {
  const gray = (edit) => { const rgba = new Uint8Array(4 * 4 * 4).fill(128).map((v, i) => (i % 4 === 3 ? 255 : v)); edit?.(rgba); return prepare(rgba, 4, 4); };
  const ref = gray();
  const solid = compare(ref, gray((p) => { p[0] = 255; }));
  const holed = compare(ref, gray((p) => { p[0] = 255; p[15 * 4 + 3] = 0; }));
  assert.ok(solid.error[0] > 1);
  close(holed.error[0], solid.error[0], 1e-6);
});
