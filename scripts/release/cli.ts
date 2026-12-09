/**
 * Entry point for every command the "Release plugins" workflow runs, so the
 * workflow YAML only calls `bun scripts/release/cli.ts <command>` and holds no
 * shell logic. Inputs come from environment variables; see each command.
 *
 *   prepare             validate inputs, write job outputs
 *   install-linux-deps  apt packages the Rust plugins need (Linux only)
 *   install-rust        install the pinned Rust toolchain
 *   prepare-ort         download and unpack the ONNX Runtime binaries used by ort-sys
 *   build-plugins       package plugins with TikTools' packager (cwd: TikTools)
 *   publish             checksum the downloaded archives and create the release
 *   --help              list the available commands
 */
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import {
  cargoLockPackageVersions,
  collectOrtFeatureSets,
  hostRustTarget,
  parseOrtDistTable,
  pluginArgs,
  releaseCreateArgs,
  renderChecksums,
  renderNotes,
  resolveTikToolsRef,
  selectOrtDistribution,
  sha256,
  validateTag,
  type OrtDistribution,
  type ReleaseFile,
} from './lib.ts';

function env(name: string, fallback?: string): string {
  const value = process.env[name] ?? fallback;
  if (value === undefined) throw new Error(`Missing environment variable ${name}`);
  return value;
}

/** Repository the release is published to. Defaults to the repository the
 * workflow itself runs in; the fork setup sets RELEASE_REPO to the canonical
 * nglmercer repo so Actions can run on the fork while releases (and the
 * installer-facing URLs in plugin manifests) stay canonical. Cross-repo
 * publishing requires RELEASE_REPO_TOKEN (see release.yml). */
function releaseRepository(): string {
  return process.env.RELEASE_REPO ?? env('GITHUB_REPOSITORY');
}

function integerEnv(name: string, fallback: number): number {
  const raw = process.env[name];
  if (!raw) return fallback;
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 1) throw new Error(`${name} must be a positive integer, got '${raw}'`);
  return Math.floor(value);
}

function run(command: string, args: string[], cwd?: string): void {
  console.log(`$ ${[command, ...args].join(' ')}`);
  const result = Bun.spawnSync({ cmd: [command, ...args], cwd, stdout: 'inherit', stderr: 'inherit' });
  if (!result.success) throw new Error(`${command} exited with code ${result.exitCode}`);
}

function capture(command: string, args: string[]): { ok: boolean; stdout: string } {
  const result = Bun.spawnSync({ cmd: [command, ...args], stdout: 'pipe', stderr: 'pipe' });
  return { ok: result.success, stdout: result.stdout.toString() };
}

function setOutput(name: string, value: string): void {
  console.log(`${name}=${value}`);
  const file = process.env.GITHUB_OUTPUT;
  if (file) appendFileSync(file, `${name}=${value}\n`);
}

function archives(directory: string): string[] {
  if (!existsSync(directory)) return [];
  return readdirSync(directory).filter((name) => name.endsWith('.plugin')).sort();
}

function requiredPathEnv(name: string): string {
  const value = env(name);
  if (!value.trim()) throw new Error(`Missing environment variable ${name}`);
  return resolve(value);
}

function pluginsRepository(): string {
  return resolve(env('TIKTOOLS_PLUGINS_REPO', '.'));
}

function collectCargoTomls(root: string): string[] {
  if (!existsSync(root)) return [];
  const output: string[] = [];
  const walk = (directory: string): void => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const path = join(directory, entry.name);
      if (entry.isDirectory()) {
        if (!['.git', 'node_modules', 'target', 'dist'].includes(entry.name)) walk(path);
      } else if (entry.isFile() && entry.name === 'Cargo.toml') {
        output.push(path);
      }
    }
  };
  walk(root);
  return output.sort();
}

function cargoHome(): string {
  return process.env.CARGO_HOME ? resolve(process.env.CARGO_HOME) : join(homedir(), '.cargo');
}

function ortExtractorBinary(repository: string): string {
  const executable = process.platform === 'win32' ? 'tiktools-release-ort-extract.exe' : 'tiktools-release-ort-extract';
  return join(repository, 'target', 'ort-extract', executable);
}

function ortSysSourceDirectory(version: string): string {
  const registrySrc = join(cargoHome(), 'registry', 'src');
  if (!existsSync(registrySrc)) throw new Error(`Cargo registry source directory does not exist: ${registrySrc}`);
  for (const indexDirectory of readdirSync(registrySrc)) {
    const candidate = join(registrySrc, indexDirectory, `ort-sys-${version}`);
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(`ort-sys ${version} was not found under ${registrySrc}; cargo fetch may have failed`);
}

function distributionArchivePath(distDirectory: string, distribution: OrtDistribution): string {
  return join(distDirectory, `${distribution.hash}.tar.lzma2`);
}

function fileSha256(path: string): string {
  return sha256(readFileSync(path));
}

function pruneDistributionCache(distDirectory: string, keepHashes: Set<string>): void {
  if (!existsSync(distDirectory)) return;
  for (const name of readdirSync(distDirectory)) {
    const match = /^([0-9a-f]{64})\.tar\.lzma2$/.exec(name);
    const temporary = /^[0-9a-f]{64}\.tar\.lzma2\.tmp-\d+$/.test(name);
    if (temporary || (match && !keepHashes.has(match[1]))) unlinkSync(join(distDirectory, name));
  }
}

async function downloadDistribution(
  distribution: OrtDistribution,
  distDirectory: string,
  deadlineMs: number,
  perDownloadSeconds: number,
): Promise<string> {
  mkdirSync(distDirectory, { recursive: true });
  const archivePath = distributionArchivePath(distDirectory, distribution);
  if (existsSync(archivePath)) {
    if (fileSha256(archivePath) === distribution.hash) {
      console.log(`ONNX Runtime archive ${distribution.hash.slice(0, 12)} is already cached`);
      return archivePath;
    }
    console.warn(`Removing corrupt cached ONNX Runtime archive ${archivePath}`);
    unlinkSync(archivePath);
  }

  let lastError: unknown = null;
  for (let attempt = 1; attempt <= 2; attempt += 1) {
    const remainingSeconds = Math.floor((deadlineMs - Date.now()) / 1000);
    if (remainingSeconds <= 0) {
      throw new Error(`ONNX Runtime preparation timed out before downloading ${distribution.url}`);
    }
    const timeoutSeconds = Math.min(perDownloadSeconds, remainingSeconds);
    try {
      console.log(`Downloading ${distribution.url} (attempt ${attempt}/2, timeout ${timeoutSeconds}s)`);
      const response = await fetch(distribution.url, { signal: AbortSignal.timeout(timeoutSeconds * 1000) });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const bytes = new Uint8Array(await response.arrayBuffer());
      const actualHash = sha256(bytes);
      if (actualHash !== distribution.hash) {
        throw new Error(`sha256 mismatch: got ${actualHash}, expected ${distribution.hash}`);
      }
      const temporary = `${archivePath}.tmp-${process.pid}`;
      writeFileSync(temporary, bytes);
      renameSync(temporary, archivePath);
      console.log(`Downloaded and verified ${bytes.length} bytes for ONNX Runtime ${distribution.hash.slice(0, 12)}`);
      return archivePath;
    } catch (error) {
      lastError = error;
      const message = error instanceof Error ? error.message : String(error);
      console.warn(`ONNX Runtime download attempt ${attempt}/2 failed: ${message}`);
    }
  }
  const message = lastError instanceof Error ? lastError.message : String(lastError);
  throw new Error(`Could not download ${distribution.url} within the configured timeout: ${message}`);
}

function extractDistribution(archivePath: string, ortCacheDirectory: string, target: string, distribution: OrtDistribution, extractor: string): void {
  const destination = join(ortCacheDirectory, 'dfbin', target, distribution.hash);
  if (existsSync(destination)) {
    if (readdirSync(destination).length > 0) {
      console.log(`ONNX Runtime ${distribution.hash.slice(0, 12)} is already extracted`);
      return;
    }
    rmSync(destination, { recursive: true, force: true });
  }

  mkdirSync(join(ortCacheDirectory, 'dfbin', target), { recursive: true });
  const temporary = `${destination}.tmp-${process.pid}`;
  rmSync(temporary, { recursive: true, force: true });
  try {
    run(extractor, [archivePath, temporary, distribution.hash]);
    renameSync(temporary, destination);
    console.log(`Extracted ONNX Runtime ${distribution.hash.slice(0, 12)} to ${destination}`);
  } catch (error) {
    rmSync(temporary, { recursive: true, force: true });
    throw error;
  }
}

async function prepareOrt(): Promise<void> {
  const repository = pluginsRepository();
  const ortCacheDirectory = requiredPathEnv('ORT_CACHE_DIR');
  const distDirectory = requiredPathEnv('ORT_DIST_CACHE');
  const perDownloadSeconds = integerEnv('ORT_DOWNLOAD_TIMEOUT_SECONDS', 90);
  const prepareTimeoutSeconds = integerEnv('ORT_PREPARE_TIMEOUT_SECONDS', 300);
  const deadlineMs = Date.now() + prepareTimeoutSeconds * 1000;

  const cargoTomls = ['plugins', 'crates']
    .flatMap((directory) => collectCargoTomls(join(repository, directory)))
    .map((path) => readFileSync(path, 'utf8'));
  const featureSets = collectOrtFeatureSets(cargoTomls);
  if (featureSets.length === 0) {
    console.log('No plugin depends on ort; ONNX Runtime prefetch is not needed');
    return;
  }

  run('cargo', ['fetch', '--locked'], repository);
  run('cargo', ['build', '--locked', '--profile', 'ort-extract', '-p', 'tiktools-release-ort-extract'], repository);
  const extractor = ortExtractorBinary(repository);
  const lock = readFileSync(join(repository, 'Cargo.lock'), 'utf8');
  const versions = cargoLockPackageVersions(lock, 'ort-sys');
  if (versions.length === 0) throw new Error('Cargo.lock does not contain ort-sys');
  const target = hostRustTarget();

  const selected = new Map<string, OrtDistribution>();
  for (const version of versions) {
    const sourceDirectory = ortSysSourceDirectory(version);
    const table = readFileSync(join(sourceDirectory, 'build', 'download', 'dist.tsv'), 'utf8');
    const distributions = parseOrtDistTable(table, target);
    if (distributions.length === 0) throw new Error(`ort-sys ${version} has no prebuilt ONNX Runtime distributions for ${target}`);
    for (const features of featureSets) {
      const distribution = selectOrtDistribution(distributions, features);
      selected.set(distribution.hash, distribution);
    }
  }

  const distributions = [...selected.values()].sort((a, b) => a.hash.localeCompare(b.hash));
  pruneDistributionCache(distDirectory, new Set(distributions.map((distribution) => distribution.hash)));
  console.log(`Preparing ${distributions.length} ONNX Runtime distribution(s) for ${target}`);
  const archives = await Promise.all(distributions.map(async (distribution) => ({
    distribution,
    archivePath: await downloadDistribution(distribution, distDirectory, deadlineMs, perDownloadSeconds),
  })));
  for (const { distribution, archivePath } of archives) {
    extractDistribution(archivePath, ortCacheDirectory, target, distribution, extractor);
  }
}

function help(): void {
  console.log(`Usage: bun scripts/release/cli.ts <command>

Commands:
  prepare             validate inputs, write job outputs
  install-linux-deps  apt packages the Rust plugins need (Linux only)
  install-rust        install the pinned Rust toolchain
  prepare-ort         download and unpack the ONNX Runtime binaries used by ort-sys
  build-plugins       package plugins with TikTools' packager (cwd: TikTools)
  publish             checksum the downloaded archives and create the release
  --help              show this help`);
}

const commands: Record<string, () => void | Promise<void>> = {
  prepare() {
    const tag = validateTag(env('TAG'));
    const exists = capture('gh', ['release', 'view', tag, '--repo', releaseRepository()]);
    if (exists.ok) throw new Error(`A release for tag '${tag}' already exists`);

    const cargoToml = readFileSync(resolve('Cargo.toml'), 'utf8');
    setOutput('tiktools_ref', resolveTikToolsRef(cargoToml, env('TIKTOOLS_REF', '')));
    setOutput('plugin_args', pluginArgs(env('PLUGINS', '')).join(' '));
  },

  'install-linux-deps'() {
    const options = ['-o', 'Acquire::Retries=2', '-o', 'Acquire::http::Timeout=30', '-o', 'Acquire::https::Timeout=30'];
    run('sudo', ['apt-get', ...options, 'update']);
    run('sudo', [
      'env',
      'DEBIAN_FRONTEND=noninteractive',
      'apt-get',
      ...options,
      'install',
      '--no-install-recommends',
      '-y',
      'g++',
      'libasound2-dev',
      'libssl-dev',
      'mold',
      'pkg-config',
    ]);
  },

  'install-rust'() {
    run('rustup', ['toolchain', 'install', env('RUSTUP_TOOLCHAIN'), '--profile', 'minimal']);
  },

  'prepare-ort': prepareOrt,

  'build-plugins'() {
    const out = resolve(env('OUT_DIR', '../out'));
    const args = env('PLUGIN_ARGS', '--all').split(/\s+/).filter(Boolean);
    // Re-validate: the value crosses a workflow boundary before reaching here.
    pluginArgs(args.filter((arg) => arg !== '--plugin' && arg !== '--all').join(','));
    run('bun', ['scripts/task.ts', 'plugins', ...args, '--out', out]);
    const built = archives(out);
    if (built.length === 0) throw new Error(`No .plugin archives were produced in ${out}`);
    console.log(`Built ${built.length} archive(s):\n${built.map((name) => `  ${name}`).join('\n')}`);
  },

  publish() {
    const dist = resolve(env('DIST_DIR', 'dist'));
    const names = archives(dist);
    if (names.length === 0) throw new Error(`No .plugin archives found in ${dist}`);
    const files: ReleaseFile[] = names.map((name) => {
      const bytes = readFileSync(join(dist, name));
      return { name, size: statSync(join(dist, name)).size, sha256: sha256(bytes) };
    });

    const checksums = renderChecksums(files);
    writeFileSync(join(dist, 'SHA256SUMS.txt'), checksums);
    console.log(checksums);

    const commit = env('GITHUB_SHA');
    const notesFile = resolve('notes.md');
    writeFileSync(notesFile, renderNotes(files, commit, env('TIKTOOLS_REF')));

    run(
      'gh',
      releaseCreateArgs({
        repository: releaseRepository(),
        tag: validateTag(env('TAG')),
        title: env('TITLE', ''),
        commit,
        notesFile,
        prerelease: env('PRERELEASE', 'false') === 'true',
        draft: env('DRAFT', 'false') === 'true',
        files: [...names, 'SHA256SUMS.txt'].map((name) => join(dist, name)),
      }),
    );
  },

  '--help': help,
  '-h': help,
  help,
};

const name = process.argv[2] ?? '';
const command = commands[name];
if (!command) {
  console.error(`Unknown command '${name}'. Commands: ${Object.keys(commands).filter((key) => !key.startsWith('-')).join(', ')}`);
  process.exit(2);
}
try {
  await command();
} catch (error) {
  const message = error instanceof Error ? error.message : String(error);
  console.error(`::error::${message}`);
  process.exit(1);
}
