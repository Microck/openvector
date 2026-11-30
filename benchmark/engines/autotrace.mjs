// AutoTrace cannot read transparency, so it gets the image flattened onto white. Its own default
// does no color reduction; front ends built on it set a color count, so a 16-color run (the
// count ImageTracer.js defaults to) is scored next to the bare defaults.
import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const version = () => { const r = spawnSync('autotrace', ['-version'], { encoding: 'utf8' }); return (String(r.stdout) + r.stderr).match(/AutoTrace version (\d+(?:\.\d+)+)/)?.[1] ?? null; };
function trace(image, args) {
  const ppm = join(image.scratch, 'autotrace.ppm'), out = join(image.scratch, 'autotrace.svg');
  writeFileSync(ppm, image.ppm());
  execFileSync('autotrace', ['-output-format', 'svg', '-output-file', out, ...args, ppm], { timeout: image.timeout, stdio: 'ignore' });
  return readFileSync(out, 'utf8');
}

export default [
  { id: 'autotrace', name: 'AutoTrace', set: 'color', settings: 'command-line defaults, on the image flattened onto white', version, trace: (image) => trace(image, []) },
  { id: 'autotrace-16', name: 'AutoTrace, 16 colors', set: 'color', settings: '`-color-count 16`, on the image flattened onto white', version, trace: (image) => trace(image, ['-color-count', '16']) },
];
