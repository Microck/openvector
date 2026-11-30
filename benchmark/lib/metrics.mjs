// Metric math for the benchmark: pure functions on RGBA pixel arrays. Chromium only rasterizes;
// everything that turns pixels into a number is here, so one module scores every engine and the
// tests can check it without a browser.

const RAD = Math.PI / 180;
const POW25_7 = 25 ** 7;
// sRGB byte -> linear light
const LINEAR = Float64Array.from({ length: 256 }, (_, v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
const labF = (t) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);

/** sRGB bytes -> CIELAB under D65. */
export function srgbToLab(r, g, b) {
  const R = LINEAR[r], G = LINEAR[g], B = LINEAR[b];
  const x = labF((R * 0.4124 + G * 0.3576 + B * 0.1805) / 0.95047), y = labF(R * 0.2126 + G * 0.7152 + B * 0.0722), z = labF((R * 0.0193 + G * 0.1192 + B * 0.9505) / 1.08883);
  return [116 * y - 16, 500 * (x - y), 200 * (y - z)];
}

/**
 * CIEDE2000 color difference (Sharma, Wu and Dalal 2005), with kL = kC = kH = 1.
 * test/metrics.test.mjs checks it against the 34 reference pairs published with that paper.
 */
export function deltaE00(L1, a1, b1, L2, a2, b2) {
  const meanC7 = ((Math.hypot(a1, b1) + Math.hypot(a2, b2)) / 2) ** 7;
  const G = 0.5 * (1 - Math.sqrt(meanC7 / (meanC7 + POW25_7)));
  const ap1 = (1 + G) * a1, ap2 = (1 + G) * a2;
  const C1 = Math.hypot(ap1, b1), C2 = Math.hypot(ap2, b2);
  const hue = (b, a) => (a === 0 && b === 0 ? 0 : (Math.atan2(b, a) / RAD + 360) % 360);
  const h1 = hue(b1, ap1), h2 = hue(b2, ap2);
  const dL = L2 - L1, dC = C2 - C1;
  let dh = 0, hm = h1 + h2;
  if (C1 * C2 !== 0) {
    dh = h2 - h1;
    if (dh > 180) dh -= 360; else if (dh < -180) dh += 360;
    if (Math.abs(h1 - h2) <= 180) hm /= 2; else hm = hm < 360 ? (hm + 360) / 2 : (hm - 360) / 2;
  }
  const dH = 2 * Math.sqrt(C1 * C2) * Math.sin((dh / 2) * RAD);
  const Lm = (L1 + L2) / 2, Cm = (C1 + C2) / 2;
  const T = 1 - 0.17 * Math.cos((hm - 30) * RAD) + 0.24 * Math.cos(2 * hm * RAD) + 0.32 * Math.cos((3 * hm + 6) * RAD) - 0.2 * Math.cos((4 * hm - 63) * RAD);
  const Cm7 = Cm ** 7;
  const Rt = -Math.sin(60 * Math.exp(-(((hm - 275) / 25) ** 2)) * RAD) * 2 * Math.sqrt(Cm7 / (Cm7 + POW25_7));
  const Sl = 1 + (0.015 * (Lm - 50) ** 2) / Math.sqrt(20 + (Lm - 50) ** 2);
  const tC = dC / (1 + 0.045 * Cm), tH = dH / (1 + 0.015 * Cm * T);
  return Math.sqrt((dL / Sl) ** 2 + tC * tC + tH * tH + Rt * tC * tH);
}

// Window starts that cover a length, the last one flush with the end
function starts(length, size, step) {
  const at = [];
  for (let p = 0; p + size < length; p += step) at.push(p);
  at.push(length - size);
  return at;
}

/**
 * Mean SSIM (Wang et al. 2004) of two luma planes on a 0-255 scale, over 8 x 8 windows that
 * overlap by half. Images under 8 px on a side use one window of that side.
 */
export function ssim(a, b, width, height) {
  const size = Math.min(8, width, height), n = size * size, C1 = (0.01 * 255) ** 2, C2 = (0.03 * 255) ** 2;
  const xs = starts(width, size, Math.max(1, size >> 1)), ys = starts(height, size, Math.max(1, size >> 1));
  let total = 0;
  for (const y of ys) for (const x of xs) {
    let sa = 0, sb = 0, saa = 0, sbb = 0, sab = 0;
    for (let yy = y; yy < y + size; yy++) for (let i = yy * width + x, end = i + size; i < end; i++) {
      const p = a[i], q = b[i];
      sa += p; sb += q; saa += p * p; sbb += q * q; sab += p * q;
    }
    const ma = sa / n, mb = sb / n;
    total += ((2 * ma * mb + C1) * (2 * (sab / n - ma * mb) + C2)) / ((ma * ma + mb * mb + C1) * (saa / n - ma * ma + sbb / n - mb * mb + C2));
  }
  return total / (xs.length * ys.length);
}

/** Edge mask: pixels whose Sobel gradient of L* is at least "threshold" L* per pixel. */
function edges(L, width, height, threshold) {
  const mask = new Uint8Array(width * height);
  for (let y = 0; y < height; y++) {
    const up = Math.max(0, y - 1) * width, mid = y * width, down = Math.min(height - 1, y + 1) * width;
    for (let x = 0; x < width; x++) {
      const l = Math.max(0, x - 1), r = Math.min(width - 1, x + 1);
      const gx = L[up + r] + 2 * L[mid + r] + L[down + r] - L[up + l] - 2 * L[mid + l] - L[down + l];
      const gy = L[down + l] + 2 * L[down + x] + L[down + r] - L[up + l] - 2 * L[up + x] - L[up + r];
      if (Math.hypot(gx, gy) / 8 >= threshold) mask[mid + x] = 1;
    }
  }
  return mask;
}
const near = (mask, x, y, width, height) => {
  for (let yy = Math.max(0, y - 1); yy <= Math.min(height - 1, y + 1); yy++) for (let xx = Math.max(0, x - 1); xx <= Math.min(width - 1, x + 1); xx++) if (mask[yy * width + xx]) return true;
  return false;
};

/**
 * F1 of two edge masks, where an edge pixel counts as matched when the other mask has an edge
 * within one pixel. Two edgeless images agree (1); edges on one side only do not (0).
 */
export function edgeF1(refMask, outMask, width, height) {
  let refEdges = 0, outEdges = 0, refFound = 0, outTrue = 0;
  for (let y = 0, i = 0; y < height; y++) for (let x = 0; x < width; x++, i++) {
    if (refMask[i]) { refEdges++; if (near(outMask, x, y, width, height)) refFound++; }
    if (outMask[i]) { outEdges++; if (near(refMask, x, y, width, height)) outTrue++; }
  }
  if (!refEdges && !outEdges) return 1;
  if (!refFound || !outTrue) return 0;
  const recall = refFound / refEdges, precision = outTrue / outEdges;
  return (2 * precision * recall) / (precision + recall);
}

/** A 5 L* per pixel gradient is a step of about 10 L* between neighbors: a faint but visible edge. */
export const EDGE_THRESHOLD = 5;

/**
 * Wraps an RGBA image for scoring. over(background) flattens it onto white (255) or black (0)
 * once and keeps the Lab planes, the luma plane and the edge mask of that side.
 */
export function prepare(rgba, width, height) {
  const n = width * height, cache = new Map();
  let opaque = true;
  for (let i = 3; i < rgba.length; i += 4) if (rgba[i] !== 255) { opaque = false; break; }
  const flatten = (bg) => {
    const rgb = new Uint8Array(n * 3), lab = new Float32Array(n * 3), luma = new Float32Array(n), L = new Float32Array(n);
    for (let p = 0; p < n; p++) {
      const a = rgba[p * 4 + 3] / 255;
      const r = Math.round(rgba[p * 4] * a + bg * (1 - a)), g = Math.round(rgba[p * 4 + 1] * a + bg * (1 - a)), b = Math.round(rgba[p * 4 + 2] * a + bg * (1 - a));
      rgb[p * 3] = r; rgb[p * 3 + 1] = g; rgb[p * 3 + 2] = b;
      const c = srgbToLab(r, g, b);
      lab[p * 3] = L[p] = c[0]; lab[p * 3 + 1] = c[1]; lab[p * 3 + 2] = c[2];
      luma[p] = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    }
    return { rgb, lab, luma, edges: edges(L, width, height, EDGE_THRESHOLD) };
  };
  return { rgba, width, height, opaque, over: (bg) => cache.get(bg) ?? cache.set(bg, flatten(bg)).get(bg) };
}

/**
 * Scores a rendered SVG against its reference; both come from prepare() at the same size.
 * Every metric is taken twice, with both images flattened onto white and onto black, and the
 * headline value is the mean of the two. A white fill where the source is transparent scores
 * zero error on white and a large one on black, so it cannot hide. When both images are fully
 * opaque the two sides are identical and only one is computed.
 *
 * leakPct is the share of fully opaque reference pixels the SVG leaves less than 98% opaque
 * (alpha under 250), as in the Vectorizely scorer. error is the per-pixel ΔE00, averaged over
 * the two backgrounds like the scores, for picking crops.
 */
export function compare(ref, out) {
  const { width, height } = ref, n = width * height;
  const error = new Float32Array(n), both = !(ref.opaque && out.opaque);
  const side = (bg) => {
    const a = ref.over(bg), b = out.over(bg);
    let sum = 0;
    for (let p = 0, i = 0; p < n; p++, i += 3) {
      if (a.rgb[i] === b.rgb[i] && a.rgb[i + 1] === b.rgb[i + 1] && a.rgb[i + 2] === b.rgb[i + 2]) continue;
      const d = deltaE00(a.lab[i], a.lab[i + 1], a.lab[i + 2], b.lab[i], b.lab[i + 1], b.lab[i + 2]);
      sum += d; error[p] += both ? d / 2 : d;
    }
    return { de00: sum / n, ssim: ssim(a.luma, b.luma, width, height), edgeF1: edgeF1(a.edges, b.edges, width, height) };
  };
  const white = side(255), black = both ? side(0) : white;
  let solid = 0, leaks = 0;
  for (let i = 3; i < ref.rgba.length; i += 4) if (ref.rgba[i] === 255) { solid++; if (out.rgba[i] < 250) leaks++; }
  return {
    de00: (white.de00 + black.de00) / 2, de00White: white.de00, de00Black: black.de00,
    ssim: (white.ssim + black.ssim) / 2, ssimWhite: white.ssim, ssimBlack: black.ssim,
    edgeF1: (white.edgeF1 + black.edgeF1) / 2, edgeF1White: white.edgeF1, edgeF1Black: black.edgeF1,
    leakPct: solid ? (100 * leaks) / solid : 0, error,
  };
}

const NUMBER = /[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?/gi;
const ARITY = { M: 2, L: 2, T: 2, H: 1, V: 1, C: 6, S: 4, Q: 4, A: 7 };
/**
 * Anchor points of an SVG: the points you would drag in an editor. Each path contributes one
 * per moveto, lineto, curve or arc (repeated arguments included; closepath adds none), and each
 * polygon or polyline one per point. Shape counts are not used, because engines pack outlines
 * into paths differently. Arc flags written without separators ("a1 1 0 011 1") would miscount;
 * none of the engines here write arcs.
 */
export function countAnchors(svg) {
  let anchors = 0;
  for (const [, , d] of svg.matchAll(/\sd=(["'])(.*?)\1/gs)) for (const [, command, args] of d.matchAll(/([MLHVCSQTA])([^MLHVCSQTAZ]*)/gi)) {
    anchors += Math.floor((args.match(NUMBER) || []).length / ARITY[command.toUpperCase()]);
  }
  for (const [, , points] of svg.matchAll(/\spoints=(["'])(.*?)\1/gs)) anchors += Math.floor((points.match(NUMBER) || []).length / 2);
  return anchors;
}

export const mean = (values) => values.reduce((sum, v) => sum + v, 0) / values.length;
export function median(values) {
  const sorted = [...values].sort((a, b) => a - b), mid = sorted.length >> 1;
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

/** Seeded PRNG (mulberry32), so resampling and the set split give the same answer on every run. */
export function random(seed) {
  return () => { let t = (seed += 0x6d2b79f5); t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}

/**
 * 95% percentile bootstrap interval of the mean, resampling images with replacement. Pass
 * per-image differences between two engines to get a paired interval: when it excludes zero,
 * the gap is unlikely to come from which images happened to be in the set.
 */
export function bootstrapMean(values, draws = 10000, seed = 20261129) {
  const next = random(seed), n = values.length, means = new Float64Array(draws);
  for (let d = 0; d < draws; d++) {
    let sum = 0;
    for (let i = 0; i < n; i++) sum += values[Math.floor(next() * n)];
    means[d] = sum / n;
  }
  means.sort();
  return [means[Math.floor(draws * 0.025)], means[Math.ceil(draws * 0.975) - 1]];
}
