/**
 * Bump plugin versions without rewriting numbers by hand.
 *
 * The version of record for each plugin is its `plugin.json`. This script
 * is the only place that knows how to move it:
 *
 *   bun run bump -- --list                        # current versions
 *   bun run bump -- patch moderation textintel    # patch-bump named plugins
 *   bun run bump -- minor event-gateway           # minor bump
 *   bun run bump -- --set moderation=0.3.0 tts=0.4.0
 *   bun run bump -- patch moderation --dry-run    # preview only
 *
 * A bump rewrites exactly two things per plugin, both derived from the
 * manifest's current version:
 *   1. `plugin.json` `"version"` (formatting-preserving replacement), and
 *   2. hardcoded `manifest.version.to_string(), "<old>"` assertions in the
 *      plugin's Rust tests.
 *
 * Plugin discovery is by directory scan (`plugins/<dir>/plugin.json`), so
 * adding a plugin needs no list edit here. After bumping, commit, sync the
 * TikTools fixtures (`bun scripts/sync-plugin-fixtures.ts` in TikTools),
 * then dispatch the Release plugins workflow with a fresh tag.
 */
import { readdir, readFile, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';

export type BumpKind = 'patch' | 'minor' | 'major';

export interface Semver {
  major: number;
  minor: number;
  patch: number;
  suffix: string;
}

export function parseSemver(value: string): Semver | null {
  const match = /^(\d+)\.(\d+)\.(\d+)(-.*)?$/.exec(value.trim());
  if (!match) return null;
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    suffix: match[4] ?? '',
  };
}

export function bumpSemver(value: string, kind: BumpKind): string | null {
  const parsed = parseSemver(value);
  if (!parsed) return null;
  if (kind === 'major') return `${parsed.major + 1}.0.0${parsed.suffix}`;
  if (kind === 'minor') return `${parsed.major}.${parsed.minor + 1}.0${parsed.suffix}`;
  return `${parsed.major}.${parsed.minor}.${parsed.patch + 1}${parsed.suffix}`;
}

export function replaceManifestVersion(source: string, next: string): string {
  return source.replace(/("version"\s*:\s*")[^"]+(")/, `$1${next}$2`);
}

export function replaceVersionAssertions(source: string, current: string, next: string): string {
  const needle = `version.to_string(), "${current}"`;
  return source.split(needle).join(`version.to_string(), "${next}"`);
}

export interface PluginEntry {
  dir: string;
  id: string;
  version: string;
  manifestPath: string;
}

export async function discoverPlugins(root: string): Promise<PluginEntry[]> {
  const pluginsDir = join(root, 'plugins');
  const dirs = (await readdir(pluginsDir, { withFileTypes: true }))
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort();
  const entries: PluginEntry[] = [];
  for (const dir of dirs) {
    const manifestPath = join(pluginsDir, dir, 'plugin.json');
    const raw = await readFile(manifestPath, 'utf8').catch(() => null);
    if (raw === null) continue;
    const manifest = JSON.parse(raw) as { id?: unknown; version?: unknown };
    if (typeof manifest.id !== 'string' || typeof manifest.version !== 'string') continue;
    entries.push({ dir, id: manifest.id, version: manifest.version, manifestPath });
  }
  return entries;
}

async function rustFiles(dir: string): Promise<string[]> {
  const srcDir = join(dir, 'src');
  const entries = await readdir(srcDir, { recursive: true, withFileTypes: true }).catch(() => []);
  return entries
    .filter((entry) => entry.isFile() && entry.name.endsWith('.rs'))
    .map((entry) => join(entry.parentPath, entry.name));
}

export interface BumpResult {
  id: string;
  dir: string;
  from: string;
  to: string;
  assertionsUpdated: number;
}

export async function bumpPlugin(
  root: string,
  entry: PluginEntry,
  nextVersion: string,
  dryRun: boolean,
): Promise<BumpResult> {
  const manifestSource = await readFile(entry.manifestPath, 'utf8');
  const updatedManifest = replaceManifestVersion(manifestSource, nextVersion);
  if (updatedManifest === manifestSource) {
    throw new Error(`${entry.dir}: plugin.json has no "version" field to replace`);
  }
  let assertionsUpdated = 0;
  const files = await rustFiles(join(root, 'plugins', entry.dir));
  const rewritten: Array<[string, string]> = [];
  for (const file of files) {
    const source = await readFile(file, 'utf8');
    const updated = replaceVersionAssertions(source, entry.version, nextVersion);
    if (updated !== source) {
      assertionsUpdated += 1;
      rewritten.push([file, updated]);
    }
  }
  if (!dryRun) {
    await writeFile(entry.manifestPath, updatedManifest);
    for (const [file, updated] of rewritten) {
      await writeFile(file, updated);
    }
  }
  return { id: entry.id, dir: entry.dir, from: entry.version, to: nextVersion, assertionsUpdated };
}

function resolveEntry(plugins: PluginEntry[], ref: string): PluginEntry {
  const byDir = plugins.find((p) => p.dir === ref);
  const byId = plugins.find((p) => p.id === ref);
  const entry = byDir ?? byId;
  if (!entry) throw new Error(`unknown plugin "${ref}" (dirs: ${plugins.map((p) => p.dir).join(', ')})`);
  return entry;
}

async function main(argv: string[]): Promise<number> {
  const root = resolve(import.meta.dir, '..');
  const args = argv.filter((a) => a !== '--');
  const dryRun = args.includes('--dry-run');
  const listOnly = args.includes('--list');
  const plugins = await discoverPlugins(root);

  if (listOnly) {
    for (const entry of plugins) console.log(`${entry.dir}\t${entry.id}\t${entry.version}`);
    return 0;
  }

  const sets = new Map<string, string>();
  const positional: string[] = [];
  let kind: BumpKind = 'patch';
  for (const arg of args) {
    if (arg === '--dry-run' || arg === '--list') continue;
    if (arg === 'patch' || arg === 'minor' || arg === 'major') {
      kind = arg;
      continue;
    }
    if (arg === '--set') continue;
    const setMatch = /^([^=]+)=(\d+\.\d+\.\d+(?:-.*)?)$/.exec(arg);
    if (setMatch) {
      sets.set(setMatch[1], setMatch[2]);
      continue;
    }
    positional.push(arg);
  }
  for (const name of sets.keys()) resolveEntry(plugins, name);
  const targets = [...new Set([...positional.map((ref) => resolveEntry(plugins, ref)), ...[...sets.keys()].map((ref) => resolveEntry(plugins, ref))])];
  if (targets.length === 0) {
    console.error('usage: bump [--list] [--dry-run] [patch|minor|major] <plugin...> [--set id=x.y.z ...]');
    return 1;
  }
  for (const entry of targets) {
    const next = sets.get(entry.dir) ?? sets.get(entry.id) ?? bumpSemver(entry.version, kind);
    if (!next || !parseSemver(next)) throw new Error(`${entry.dir}: cannot bump "${entry.version}"`);
    const result = await bumpPlugin(root, entry, next, dryRun);
    console.log(
      `${dryRun ? 'would bump' : 'bumped'} ${result.dir} (${result.id}): ${result.from} -> ${result.to}` +
        ` (${result.assertionsUpdated} test assertion file${result.assertionsUpdated === 1 ? '' : 's'} updated)`,
    );
  }
  if (!dryRun) {
    console.log('next: bun run check && bun run test && cargo test --workspace --locked');
    console.log('then: sync TikTools fixtures (bun scripts/sync-plugin-fixtures.ts in TikTools), commit, and dispatch the Release plugins workflow with a new tag.');
  }
  return 0;
}

if (import.meta.main) {
  main(process.argv.slice(2)).then(
    (code) => process.exit(code),
    (error: unknown) => {
      console.error(error instanceof Error ? error.message : String(error));
      process.exit(1);
    },
  );
}
