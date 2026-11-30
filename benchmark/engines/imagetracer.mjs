// ImageTracer.js with its 'default' preset (16 colors).
import ImageTracer from 'imagetracerjs';

export default {
  id: 'imagetracer',
  name: 'ImageTracer.js',
  set: 'color',
  settings: "the 'default' preset",
  version: () => ImageTracer.versionnumber,
  trace: (image) => ImageTracer.imagedataToSVG({ width: image.width, height: image.height, data: new Uint8ClampedArray(image.rgba) }, 'default'),
};
