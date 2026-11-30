// VTracer, the WebAssembly build its authors publish to npm, at the library defaults.
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const vtracer = require('@visioncortex/vtracer');

export default {
  id: 'vtracer',
  name: 'VTracer',
  set: 'color',
  settings: 'library defaults',
  version: () => require('@visioncortex/vtracer/package.json').version,
  trace: (image) => vtracer.convertPixels(image.rgba, image.width, image.height),
};
