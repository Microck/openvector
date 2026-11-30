// OpenVector's command-line tool at its defaults. Build it first:
//   cargo build --release --manifest-path ../rust/Cargo.toml -p openvector-cli
// OPENVECTOR_BIN points at another binary; OPENVECTOR_COMMIT labels the build in the results.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const bin = process.env.OPENVECTOR_BIN || fileURLToPath(new URL('../../rust/target/release/openvector', import.meta.url));

export default {
  id: 'openvector',
  name: 'OpenVector',
  set: 'color',
  settings: '`openvector vectorize` with no options (automatic mode)',
  version: () => (existsSync(bin) ? execFileSync(bin, ['--version'], { encoding: 'utf8' }).trim() + (process.env.OPENVECTOR_COMMIT ? ' (' + process.env.OPENVECTOR_COMMIT + ')' : '') : null),
  // Development builds share a version number, so the binary's hash is what tells the harness
  // that cached traces came from another build.
  build: () => createHash('sha256').update(readFileSync(bin)).digest('hex'),
  trace(image) {
    const out = join(image.scratch, 'openvector.svg');
    execFileSync(bin, ['vectorize', image.file, '--output', out, '--force'], { timeout: image.timeout, stdio: ['ignore', 'ignore', 'pipe'] });
    return readFileSync(out, 'utf8');
  },
};
