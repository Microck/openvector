#!/usr/bin/env node
// Capture native fitted geometry for openvector export-* commands.
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { resolve, basename } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createRequire } from 'node:module';

const help = `Usage: node prepare_export.mjs IMAGE --output DOCUMENT.json [options]

Trace once with the installed openvector Node addon, then reuse the JSON with
openvector export-svg, export-pdf, export-eps, export-ai, export-dxf, export-emf.

  --output PATH          Required new JSON file; never overwrite existing files.
  --module PATH          Explicit npm/index.mjs from an installed package or build.
  --batch-settings PATH  Run native batch controls on this one image instead of auto.
  --profile-record PATH  Replay a record from profiles show instead of auto.
  --shrink-source        Apply native source reduction before tracing.
  --help                Show this help.

Run from a project containing the openvector package, or supply --module.
--batch-settings and --profile-record are mutually exclusive. This helper does
not execute CLI --edits plans. The output uses grouped-cutouts explicitly.
For EMF, add your actual referenceDevice metrics to the JSON before exporting.
`;

function parse(argv) {
  const options = {};
  const positional = [];
  const values = new Set(['--output', '--module', '--batch-settings', '--profile-record']);
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--') { positional.push(...argv.slice(i + 1)); break; }
    if (arg === '--help') return { help: true };
    if (arg === '--shrink-source') { options.shrink = true; continue; }
    if (values.has(arg)) {
      if (options[arg] !== undefined || !argv[i + 1] || argv[i + 1].startsWith('--')) {
        throw new Error(`Supply exactly one value for ${arg}.`);
      }
      options[arg] = argv[++i];
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else positional.push(arg);
  }
  if (positional.length !== 1 || !options['--output']) {
    throw new Error('Supply one image and --output DOCUMENT.json. Use --help for syntax.');
  }
  if (options['--batch-settings'] && options['--profile-record']) {
    throw new Error('Choose --batch-settings or --profile-record.');
  }
  return { ...options, image: resolve(positional[0]), output: resolve(options['--output']) };
}

function objectFile(path) {
  const value = JSON.parse(readFileSync(path, 'utf8'));
  if (!value || Array.isArray(value) || typeof value !== 'object') {
    throw new Error(`${path} must contain a JSON object.`);
  }
  return value;
}

async function main() {
  const args = parse(process.argv.slice(2));
  if (args.help) { process.stdout.write(help); return; }
  if (existsSync(args.output)) throw new Error(`Output already exists: ${args.output}`);

  const requireFromProject = createRequire(resolve(process.cwd(), 'openvector-skill-loader.cjs'));
  let modulePath;
  try {
    modulePath = args['--module'] ? resolve(args['--module']) : requireFromProject.resolve('openvector');
  } catch {
    throw new Error('Cannot resolve openvector from the current project. Install it locally or supply --module /absolute/path/to/npm/index.mjs.');
  }
  const { CoreSession } = await import(pathToFileURL(modulePath).href);
  const document = new CoreSession().createDocument();
  document.setSource(readFileSync(args.image), args.image);
  if (args.shrink) document.shrinkSource();
  // Match resolve_image_filename exactly: suffix matching is case-sensitive.
  let separator = args.image.lastIndexOf('/');
  if (separator < 0) separator = args.image.lastIndexOf('\\');
  const dot = args.image.lastIndexOf('.');
  let extension = dot >= 0 && dot >= separator ? args.image.slice(dot) : '';
  if (extension === '.jpg') extension = '.jpeg';
  if (extension === '.tif') extension = '.tiff';

  let result;
  let workflow;
  if (args['--batch-settings']) {
    workflow = 'batch';
    result = document.runBatchImage({ ...objectFile(args['--batch-settings']), extension });
  } else if (args['--profile-record']) {
    workflow = 'advanced-profile';
    const profile = objectFile(args['--profile-record']);
    document.commitSettings(profile.settings);
    result = document.runAdvancedProfile(profile, { backup: [], customized: false });
    if (!result) throw new Error('This profile does not process. Choose a processing palette mode; see edits-and-tuning.md.');
  } else {
    workflow = 'automatic';
    result = document.runAutomatic({ extension });
  }
  if (result.state.status !== 0 || !result.state.fittingComplete) {
    throw new Error(`Tracing did not complete successfully (status ${result.state.status}).`);
  }
  const snapshot = document.snapshot({ fitting: true, segmentation: 'regions' });
  if (!snapshot.fitting?.complete || !snapshot.segmentation) {
    throw new Error('Native snapshot lacks completed fitting or segmentation.');
  }
  const [width, height] = snapshot.dimensions.original;
  const output = {
    width,
    height,
    geometry: snapshot.fitting.geometry,
    palette: Array.from(snapshot.segmentation.palette),
    hiddenRegions: Array.from(document.background().hiddenRegions),
    layout: 'grouped-cutouts',
    thinStroke: false,
    _trace: {
      sourceFilename: basename(args.image),
      extension,
      workflow,
      dimensions: snapshot.dimensions,
      settings: snapshot.settings,
      randomState: snapshot.randomState,
    },
  };
  writeFileSync(args.output, JSON.stringify(output) + '\n', { flag: 'wx' });
  process.stderr.write(`Saved fitted geometry: ${args.output}\n`);
}

main().catch(error => { process.stderr.write(`${error.message}\n`); process.exitCode = 1; });
