// Potrace traces black and white only, so it runs on the line art subset. It cannot read
// transparency or gray: the image is flattened onto white and thresholded at 50% gray.
import { execFileSync, spawnSync } from 'node:child_process';

export default {
  id: 'potrace',
  name: 'Potrace',
  set: 'bw',
  settings: 'command-line defaults, on the image thresholded at 50% gray',
  version: () => spawnSync('potrace', ['--version'], { encoding: 'utf8' }).stdout?.match(/potrace (\d+(?:\.\d+)+)/)?.[1] ?? null,
  trace: (image) => execFileSync('potrace', ['-s', '-o', '-', '-'], { input: image.pbm(), timeout: image.timeout, maxBuffer: 1 << 30, stdio: ['pipe', 'pipe', 'ignore'] }).toString(),
};
