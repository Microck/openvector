import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {fixedDecimal, streamFixedDecimal} from '../../src/decimal-format.mjs';
import {readVectorOutput, walkVectorOutput} from '../../src/vector-output.mjs';

const hex = byte => byte.toString(16).padStart(2, '0');
const rgb = ([blue, green, red]) => '#' + [red, green, blue].map(hex).join('');
const hundredths = value => Number(streamFixedDecimal(value, 2).replace('.', ''));

const cutoutStyle = '<style>@supports (mix-blend-mode:plus-lighter){.openvector-cutouts path{mix-blend-mode:plus-lighter}.openvector-cutouts .openvector-backing{display:none}}</style>';
const cutoutGroup = '<g transform="scale(.01)" class="openvector-cutouts" style="isolation:isolate">';

function pathEncoder() {
  let previous = '', position = [0, 0];
  return (type, coords) => {
    const absolute = coords.map(hundredths);
    const relative = absolute.map((v, i) => v - position[i % 2]);
    const choices = [[type, absolute], [type.toLowerCase(), relative]];
    if (type === 'L') {
      for (const [axis, op] of ['H', 'V'].entries()) {
        if (relative[1 - axis] === 0)
          choices.push([op, [absolute[axis]]], [op.toLowerCase(), [relative[axis]]]);
      }
    }
    let shortest;
    for (const [op, values] of choices) {
      const implicit = op === previous && op.toUpperCase() !== 'M' ||
        (previous === 'M' && op === 'L') || (previous === 'm' && op === 'l');
      const text = (implicit ? '' : op) + values.map((v, i) =>
        ((i || implicit) && v >= 0 ? ' ' : '') + v).join('');
      if (!shortest || text.length < shortest.text.length) shortest = {op, text};
    }
    previous = shortest.op;
    position = absolute.slice(-2);
    return shortest.text;
  }
}

function canvasPaint({width, height, geometry, hiddenSize}) {
  if (hiddenSize) return;
  const sides = [[], [], [], []], channels = [0n, 0n, 0n];
  let pixels = 0n;
  for (const {pixelCount, bgra, edges} of geometry.regions) {
    if (bgra[3] !== 255 || !Number.isInteger(pixelCount) || pixelCount < 0) return;
    pixels += BigInt(pixelCount);
    for (let i = 0; i < 3; i++) channels[i] += BigInt(pixelCount) * BigInt(bgra[i]);
    for (const [, type, neighbor, start, end] of edges) {
      if (neighbor !== -1) continue;
      if (type !== 0) return;
      const a = geometry.nodes[start], b = geometry.nodes[end];
      if (a.x === b.x && (a.x === 0 || a.x === width))
        sides[a.x === 0 ? 0 : 1].push([Math.min(a.y,b.y),Math.max(a.y,b.y)]);
      else if (a.y === b.y && (a.y === 0 || a.y === height))
        sides[a.y === 0 ? 2 : 3].push([Math.min(a.x,b.x),Math.max(a.x,b.x)]);
      else return;
    }
  }
  if (pixels !== BigInt(width) * BigInt(height)) return;
  for (const [i, side] of sides.entries()) {
    let covered = 0;
    for (const [start,end] of side.sort(([a,b],[c,d]) => a-c || b-d)) {
      if (start !== covered) return;
      covered = end;
    }
    if (covered !== (i < 2 ? height : width)) return;
  }
  return rgb(channels.map(total => Number((total + pixels / 2n) / pixels)));
}

// Independent byte reference for application exports and edit replays.
export function documentSvg(input) {
  const opts = readVectorOutput(input, 'SVG');
  const {width, height, outputWidth, outputHeight, shapeMode, thinStroke, geometry} = opts;
  let svg = `<?xml version="1.0" encoding="UTF-8"?><svg width="${outputWidth}pt" height="${outputHeight}pt" viewBox="0 0 ${width} ${height}" version="1.1" xmlns="http://www.w3.org/2000/svg">`;
  const cutouts = shapeMode && !thinStroke && geometry.regions.length > 1;
  const canvas = cutouts && canvasPaint(opts);
  if (cutouts) {
    svg += cutoutStyle;
    if (canvas) svg += `<rect width="${width}" height="${height}" fill="${canvas}"/>`;
    svg += cutoutGroup;
  } else svg += '<g transform="scale(.01)">';

  let group = '', backing = false, command;
  function finishBacking() {
    if (backing) svg += '</g>';
    backing = false;
  }
  function path(color) {
    const paint = rgb(color);
    svg += '<path';
    if (paint !== group) svg += ` fill="${paint}"`;
    if (thinStroke) svg += ` stroke="${paint}" stroke-width="9.375"`;
    if (color[3] < 251) svg += ` opacity="${fixedDecimal(color[3] / 255, 2)}"`;
    svg += ' d="';
    command = pathEncoder();
  }
  walkVectorOutput(geometry, opts, {
    acceptColor: color => color[3] > 10,
    beginCutoutBacking: thinStroke || canvas ? undefined : color => {
      if (!backing) svg += '<g class="openvector-backing">';
      backing = true;
      path(color);
    },
    beginGroup(color) {
      finishBacking();
      group = rgb(color);
      svg += `<g id="${group}${hex(color[3])}" fill="${group}">`;
    },
    endGroup() { svg += '</g>'; group = ''; },
    beginShape(color) { finishBacking(); path(color); },
    endShape() { svg += 'Z"/>'; },
    line(a, b, start) {
      if (start) svg += command('M', [a.x, a.y]);
      svg += command('L', [b.x, b.y]);
    },
    cubic(points, start) {
      if (start) svg += command('M', points.slice(0, 2));
      svg += command('C', points.slice(2));
    },
  });
  finishBacking();
  return svg + '</g></svg>';
}

// Archived files contain absolute coordinates and explicit paint on every path.
// Check each primary path byte-for-byte after translating its numeric syntax.
// The geometry-based reference above also verifies the extra cutout backings.
export function assertCapturedDrawing(actual, expected, label) {
  const source = expected.toString();
  if (!source.startsWith('<?xml')) {
    assert.deepEqual(actual, expected, label);
    return;
  }
  const root = source.match(/<svg [^>]+>/)[0];
  const prefix = '<?xml version="1.0" encoding="UTF-8"?>' + root;
  const current = actual.toString();
  assert.ok(current.startsWith(prefix) && current.endsWith('</g></svg>'), label);
  let layers = current.slice(prefix.length, -10);
  if (layers.startsWith('<style>')) {
    const [, width, height] = root.match(/viewBox="0 0 (\d+) (\d+)"/);
    const backing = new RegExp(`(</style>)<rect width="${width}" height="${height}" fill="#[a-f0-9]{6}"/>`);
    layers = layers.replace(backing, '$1');
    const wrapper = cutoutStyle + cutoutGroup;
    assert.ok(layers.startsWith(wrapper), label);
    layers = layers.slice(wrapper.length).replace(/^<g class="openvector-backing">(?:<path fill="#[a-f0-9]{6}" d="[^"]+Z"\/>)+<\/g>/, '');
  } else {
    const wrapper = '<g transform="scale(.01)">';
    assert.ok(layers.startsWith(wrapper), label);
    layers = layers.slice(wrapper.length);
  }
  let group = '';
  const primary = source.split(root)[1].split('</svg>')[0].trim().replace(/>\s+</g, '><')
    .replace(/<g id="(#[a-f\d]{8})">|<\/g>|<path [^>]+>/g, (tag, id) => {
      if (id) {
        group = id.slice(0, 7);
        return `<g id="${id}" fill="${group}">`;
      }
      if (tag === '</g>') { group = ''; return tag; }
      if (group) tag = tag.replace(` fill="${group}"`, '');
      return tag.replace(' opacity="1.00"', '').replace('stroke-width="0.09375"', 'stroke-width="9.375"')
        .replace(/d="([^"]+)"\s*\/>/, (_, path) => {
          const encode = pathEncoder();
          const tokens = path.trim().split(/\s+/), parts = [];
          for (let i = 0; i < tokens.length;) {
            const op = tokens[i++];
            if (op === 'Z') { parts.push('Z'); continue; }
            assert.ok(['M','L','C'].includes(op), label);
            const end = i + (op === 'C' ? 6 : 2);
            parts.push(encode(op, tokens.slice(i, end).map(Number)));
            i = end;
          }
          return 'd="' + parts.join('') + '"/>';
        });
    });
  assert.equal(layers, primary, label);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [actual, expected] = JSON.parse(readFileSync(0, 'utf8'));
  assertCapturedDrawing(Buffer.from(actual), Buffer.from(expected), 'captured SVG drawing');
}
