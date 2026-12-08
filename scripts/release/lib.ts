/**
 * Pure helpers for the "Release plugins" workflow. Kept free of I/O so they are
 * unit-tested (`lib.test.ts`); `cli.ts` wires them to the runner.
 */
import { createHash } from 'node:crypto';

const TAG = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const REF = /^[A-Za-z0-9][A-Za-z0-9._/-]{0,199}$/;
const PLUGIN_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const SDK_REV = /^tiktools-plugin-sdk\s*=.*\brev\s*=\s*"([0-9a-f]{40})"/m;

export function validateTag(tag: string): string {
  if (!TAG.test(tag)) {
    throw new Error(`Invalid tag '${tag}' (letters, digits, '.', '_' and '-' only)`);
  }
  return tag;
}

/** The explicit ref when given, otherwise the TikTools rev pinned in Cargo.toml. */
export function resolveTikToolsRef(cargoToml: string, requested: string): string {
  const explicit = requested.replace(/\s+/g, '');
  const ref = explicit || SDK_REV.exec(cargoToml)?.[1] || '';
  if (!ref) throw new Error('Could not read the TikTools rev from Cargo.toml; pass tiktools_ref');
  if (!REF.test(ref) || ref.includes('..')) throw new Error(`Invalid tiktools_ref '${ref}'`);
  return ref;
}

/** Comma-separated plugin names to packager arguments; empty selects all. */
export function pluginArgs(input: string): string[] {
  const names = input.split(',').map((name) => name.trim()).filter(Boolean);
  for (const name of names) {
    if (!PLUGIN_NAME.test(name)) throw new Error(`Invalid plugin name '${name}'`);
  }
  return names.length === 0 ? ['--all'] : names.flatMap((name) => ['--plugin', name]);
}

export function sha256(bytes: Uint8Array): string {
  return createHash('sha256').update(bytes).digest('hex');
}

export type OrtDistribution = {
  target: string;
  features: string[];
  url: string;
  hash: string;
};

const ORT_ACCELERATOR_FEATURES = new Set([
  'training',
  'tensorrt',
  'openvino',
  'onednn',
  'directml',
  'nnapi',
  'coreml',
  'xnnpack',
  'rocm',
  'acl',
  'armnn',
  'tvm',
  'migraphx',
  'rknpu',
  'vitis',
  'cann',
  'qnn',
  'webgpu',
  'azure',
  'nvrtx',
  'vsinpu',
]);

export function cargoLockPackageVersions(lock: string, packageName: string): string[] {
  const versions = new Set<string>();
  for (const block of lock.split('[[package]]').slice(1)) {
    const name = /^name\s*=\s*"([^"]+)"/m.exec(block)?.[1];
    const version = /^version\s*=\s*"([^"]+)"/m.exec(block)?.[1];
    if (name === packageName && version) versions.add(version);
  }
  return [...versions].sort();
}

export function parseOrtDistTable(tsv: string, target: string): OrtDistribution[] {
  const distributions: OrtDistribution[] = [];
  for (const line of tsv.split(/\r?\n/)) {
    if (!line || line.startsWith('#')) continue;
    const columns = line.split('\t');
    if (columns.length < 4 || columns[0] !== target) continue;
    const [rowTarget, featureList, url, hash] = columns;
    if (!/^https:\/\//.test(url)) throw new Error(`Unsafe ONNX Runtime distribution URL '${url}'`);
    if (!/^[0-9a-f]{64}$/.test(hash)) throw new Error(`Invalid ONNX Runtime distribution hash '${hash}'`);
    distributions.push({
      target: rowTarget,
      features: featureList === 'none' ? [] : featureList.split(',').filter(Boolean).sort(),
      url,
      hash,
    });
  }
  return distributions;
}

export function hostRustTarget(platform = process.platform, arch = process.arch): string {
  if (platform === 'linux' && arch === 'x64') return 'x86_64-unknown-linux-gnu';
  if (platform === 'win32' && arch === 'x64') return 'x86_64-pc-windows-msvc';
  throw new Error(`Unsupported ONNX Runtime prefetch host ${platform}/${arch}`);
}

function tomlArrayStrings(text: string): string[] {
  return [...text.matchAll(/["']([^"']+)["']/g)].map((match) => match[1]);
}

function addOrtFeatures(text: string, output: Set<string>): void {
  for (const match of text.matchAll(/features\s*=\s*\[([\s\S]*?)\]/g)) {
    for (const feature of tomlArrayStrings(match[1])) {
      if (ORT_ACCELERATOR_FEATURES.has(feature)) output.add(feature);
      if (feature === 'cuda') output.add('cuda13');
    }
  }
}

export function ortAcceleratorFeaturesFromCargoToml(cargoToml: string): string[] | null {
  const features = new Set<string>();
  let foundOrt = false;

  for (const match of cargoToml.matchAll(/^\s*ort\s*=\s*\{([\s\S]*?)\}/gm)) {
    foundOrt = true;
    addOrtFeatures(match[1], features);
  }
  if (/^\s*ort\s*=\s*["']/m.test(cargoToml)) foundOrt = true;

  const tableStart = /^\[dependencies\.ort\]\s*$/m.exec(cargoToml);
  if (tableStart) {
    foundOrt = true;
    const rest = cargoToml.slice(tableStart.index + tableStart[0].length);
    const nextTable = /^\[/m.exec(rest);
    addOrtFeatures(nextTable ? rest.slice(0, nextTable.index) : rest, features);
  }

  if (!foundOrt) return null;
  if (features.has('tensorrt')) features.add('cuda13');
  return [...features].sort();
}

export function collectOrtFeatureSets(cargoTomls: string[]): string[][] {
  const sets = new Map<string, string[]>();
  for (const cargoToml of cargoTomls) {
    const features = ortAcceleratorFeaturesFromCargoToml(cargoToml);
    if (features === null) continue;
    sets.set(JSON.stringify(features), features);
  }
  return [...sets.values()].sort((a, b) => a.length - b.length || JSON.stringify(a).localeCompare(JSON.stringify(b)));
}

export function selectOrtDistribution(distributions: OrtDistribution[], features: string[]): OrtDistribution {
  if (distributions.length === 0) throw new Error('No ONNX Runtime distributions are available for this target');
  const wanted = new Set(features);
  const scored = distributions.map((distribution) => ({
    distribution,
    common: distribution.features.filter((feature) => wanted.has(feature)).length,
  })).sort((a, b) => b.common - a.common);

  const exact = scored.find(({ distribution }) => {
    const missing = distribution.features.filter((feature) => !wanted.has(feature)).length;
    const extra = features.filter((feature) => !distribution.features.includes(feature)).length;
    return missing + extra === 0;
  });
  if (exact) return exact.distribution;
  if (scored[0].common !== features.length) {
    throw new Error(`No ONNX Runtime distribution provides the requested features: ${features.join(',')}`);
  }
  return scored[0].distribution;
}

export type ReleaseFile = { name: string; size: number; sha256: string };

export function humanSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KiB', 'MiB', 'GiB'];
  let value = bytes;
  let unit = -1;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(1)} ${units[unit]}`;
}

/** `sha256sum`-compatible listing, sorted by file name. */
export function renderChecksums(files: ReleaseFile[]): string {
  return [...files]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((file) => `${file.sha256}  ${file.name}`)
    .join('\n') + '\n';
}

export function renderNotes(files: ReleaseFile[], commit: string, tiktoolsRef: string): string {
  const rows = [...files]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((file) => `| \`${file.name}\` | ${humanSize(file.size)} |`);
  return [
    `TikTools plugin archives built from \`${commit.slice(0, 7)}\` with TikTools \`${tiktoolsRef.slice(0, 12)}\`.`,
    '',
    'Archives are named `<plugin-id>-<version>-<target>.plugin`; pick the one matching your OS',
    '(`linux-x64-gnu` or `win32-x64-msvc`). Declarative plugins (`<plugin-id>-<version>.plugin`)',
    'work on every platform. Verify downloads with `SHA256SUMS.txt`.',
    '',
    '| Archive | Size |',
    '| --- | --- |',
    ...rows,
    '',
  ].join('\n');
}

export function releaseCreateArgs(options: {
  repository: string;
  tag: string;
  title: string;
  commit: string;
  notesFile: string;
  prerelease: boolean;
  draft: boolean;
  files: string[];
}): string[] {
  return [
    'release',
    'create',
    options.tag,
    '--repo',
    options.repository,
    '--target',
    options.commit,
    '--title',
    options.title || options.tag,
    '--notes-file',
    options.notesFile,
    ...(options.prerelease ? ['--prerelease'] : []),
    ...(options.draft ? ['--draft'] : []),
    ...options.files,
  ];
}
