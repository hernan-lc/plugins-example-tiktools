/**
 * Mirror a plugin release between repositories.
 *
 * Releases are built and published where the workflow runs — normally the
 * `hernan-lc` fork, whose Actions are enabled (the canonical account's are
 * billing-locked). Users install from the canonical
 * `nglmercer/plugins-example-tiktools` repository (the URL in plugin
 * manifests), so this script copies the release there:
 *
 *   bun scripts/release/mirror.ts --tag v1.0.0 [--dry-run] [--force]
 *   bun scripts/release/mirror.ts --from hernan-lc/plugins-example-tiktools \
 *       --to nglmercer/plugins-example-tiktools --tag v1.0.0
 *
 * Anyone with `gh` authenticated for both repos can run it — that is the
 * point: building a release needs no canonical-account Actions minutes.
 * Source assets are downloaded from the source release, verified against
 * its `SHA256SUMS.txt`, and recreated byte-identically on the target.
 *
 * Semantics by target state:
 *   - target release absent            -> create it (same tag/title/notes)
 *   - identical names + digests        -> no-op (already mirrored)
 *   - target missing some assets only  -> upload the missing ones
 *   - digests differ / extra assets    -> refuse, unless --force recreates
 *
 * `--force` deletes the target release (and its tag) and recreates it from
 * the source. `--dry-run` prints the plan and changes nothing.
 */
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { releaseCreateArgs, sha256 } from './lib.ts';

export interface MirrorOptions {
  from: string;
  to: string;
  tag: string;
  dryRun: boolean;
  force: boolean;
}

export const DEFAULT_SOURCE = 'hernan-lc/plugins-example-tiktools';
export const DEFAULT_TARGET = 'nglmercer/plugins-example-tiktools';

export function parseMirrorArgs(argv: string[]): MirrorOptions {
  const options: MirrorOptions = { from: DEFAULT_SOURCE, to: DEFAULT_TARGET, tag: '', dryRun: false, force: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === '--dry-run') options.dryRun = true;
    else if (arg === '--force') options.force = true;
    else if (arg === '--from') options.from = argv[++i] ?? options.from;
    else if (arg === '--to') options.to = argv[++i] ?? options.to;
    else if (arg === '--tag') options.tag = argv[++i] ?? '';
    else if (arg.startsWith('--from=')) options.from = arg.slice('--from='.length);
    else if (arg.startsWith('--to=')) options.to = arg.slice('--to='.length);
    else if (arg.startsWith('--tag=')) options.tag = arg.slice('--tag='.length);
    else if (arg === '--help' || arg === '-h') throw new Error('usage');
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!options.tag) throw new Error('--tag is required');
  return options;
}

export interface AssetDigest {
  name: string;
  digest: string;
}

export type MirrorAction = 'create' | 'noop' | 'upload' | 'recreate' | 'refuse';

export interface MirrorPlan {
  action: MirrorAction;
  missing: string[];
  differing: string[];
}

export function decideMirror(
  source: AssetDigest[],
  target: AssetDigest[] | null,
  force: boolean,
): MirrorPlan {
  if (!target) return { action: 'create', missing: source.map((a) => a.name), differing: [] };
  const targetByName = new Map(target.map((a) => [a.name, a.digest]));
  const sourceByName = new Map(source.map((a) => [a.name, a.digest]));
  const missing = source.filter((a) => !targetByName.has(a.name)).map((a) => a.name);
  const differing = source
    .filter((a) => targetByName.has(a.name) && targetByName.get(a.name) !== a.digest)
    .map((a) => a.name);
  const extra = target.filter((a) => !sourceByName.has(a.name)).map((a) => a.name);
  const conflicts = [...differing, ...extra];
  if (conflicts.length > 0) {
    return force
      ? { action: 'recreate', missing, differing: conflicts }
      : { action: 'refuse', missing, differing: conflicts };
  }
  if (missing.length > 0) return { action: 'upload', missing, differing: [] };
  return { action: 'noop', missing: [], differing: [] };
}

/** Verifies every `SHA256SUMS.txt` entry against the files in `dir`. */
export function verifyChecksums(dir: string, sumsText: string): void {
  for (const line of sumsText.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = /^([0-9a-f]{64})  (.+)$/.exec(trimmed);
    if (!match) throw new Error(`malformed SHA256SUMS line: ${line}`);
    const [, expected, name] = match;
    const bytes = readFileSync(join(dir, name!));
    if (sha256(bytes) !== expected) throw new Error(`checksum mismatch for ${name}`);
  }
}

function gh(args: string[]): string {
  return execFileSync('gh', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
}

interface ReleaseInfo {
  name: string;
  body: string;
  prerelease: boolean;
  targetCommitish: string;
  assets: AssetDigest[];
}

function releaseInfo(repo: string, tag: string): ReleaseInfo | null {
  try {
    const out = gh(['api', `repos/${repo}/releases/tags/${tag}`]);
    const parsed = JSON.parse(out) as {
      name?: string;
      body?: string;
      prerelease?: boolean;
      target_commitish?: string;
      assets?: Array<{ name: string; digest?: string }>;
    };
    return {
      name: parsed.name ?? tag,
      body: parsed.body ?? '',
      prerelease: parsed.prerelease ?? false,
      targetCommitish: parsed.target_commitish ?? '',
      assets: (parsed.assets ?? []).map((a) => ({ name: a.name, digest: a.digest ?? '' })),
    };
  } catch {
    return null;
  }
}

async function main(argv: string[]): Promise<number> {
  const options = parseMirrorArgs(argv);
  const source = releaseInfo(options.from, options.tag);
  if (!source) throw new Error(`no release ${options.tag} on ${options.from}`);
  const target = releaseInfo(options.to, options.tag);
  const plan = decideMirror(source.assets, target?.assets ?? null, options.force);

  console.log(`${options.from}@${options.tag} -> ${options.to}@${options.tag}: ${plan.action}`);
  if (plan.missing.length > 0) console.log(`  missing on target: ${plan.missing.join(', ')}`);
  if (plan.differing.length > 0) console.log(`  differing on target: ${plan.differing.join(', ')}`);
  if (plan.action === 'noop') {
    console.log('already mirrored (digests match)');
    return 0;
  }
  if (plan.action === 'refuse') {
    console.error('target has differing/extra assets; re-run with --force to recreate the target release');
    return 1;
  }
  if (options.dryRun) {
    console.log('dry-run: no changes made');
    return 0;
  }

  const dir = mkdtempSync(join(tmpdir(), 'plugins-mirror-'));
  try {
    gh(['release', 'download', options.tag, '--repo', options.from, '--dir', dir]);
    const sumsPath = join(dir, 'SHA256SUMS.txt');
    let sums: string | null = null;
    try {
      sums = readFileSync(sumsPath, 'utf8');
    } catch {
      sums = null;
    }
    if (sums) verifyChecksums(dir, sums);
    const files = readdirSync(dir).sort();
    const notesPath = join(dir, 'mirror-notes.md');
    writeFileSync(notesPath, source.body);

    if (plan.action === 'recreate') {
      console.log(`recreating ${options.to}@${options.tag} from source assets`);
      execFileSync('gh', ['release', 'delete', options.tag, '--repo', options.to, '--yes'], { stdio: 'inherit' });
    }
    if (plan.action === 'create' || plan.action === 'recreate') {
      const args = releaseCreateArgs({
        repository: options.to,
        tag: options.tag,
        title: source.name,
        commit: source.targetCommitish,
        notesFile: notesPath,
        prerelease: source.prerelease,
        draft: false,
        files: files.filter((f) => f !== 'mirror-notes.md').map((f) => join(dir, f)),
      });
      execFileSync('gh', args, { stdio: 'inherit' });
    } else if (plan.action === 'upload') {
      const missingPaths = plan.missing.map((name) => join(dir, name));
      execFileSync('gh', ['release', 'upload', options.tag, '--repo', options.to, ...missingPaths], { stdio: 'inherit' });
    }
    console.log(`mirrored ${options.tag} to ${options.to}`);
    return 0;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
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
