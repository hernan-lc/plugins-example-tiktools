import { afterEach, beforeEach, describe, expect, it } from 'bun:test';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  bumpPlugin,
  bumpSemver,
  discoverPlugins,
  replaceManifestVersion,
  replaceVersionAssertions,
} from './bump-plugins.ts';

let root = '';

async function writeFixturePlugin(dir: string, id: string, version: string) {
  const base = join(root, 'plugins', dir);
  await mkdir(join(base, 'src'), { recursive: true });
  await writeFile(
    join(base, 'plugin.json'),
    `{\n  "id": "${id}",\n  "version": "${version}",\n  "name": "Fixture"\n}\n`,
  );
  await writeFile(
    join(base, 'src', 'main.rs'),
    `fn main() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn manifest_version() {\n        assert_eq!(manifest.version.to_string(), "${version}");\n    }\n}\n`,
  );
}

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), 'bump-plugins-test-'));
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

describe('semver bump kinds', () => {
  it('bumps patch, minor and major deterministically', () => {
    expect(bumpSemver('1.2.3', 'patch')).toBe('1.2.4');
    expect(bumpSemver('1.2.3', 'minor')).toBe('1.3.0');
    expect(bumpSemver('1.2.3', 'major')).toBe('2.0.0');
    expect(bumpSemver('0.1.0', 'minor')).toBe('0.2.0');
    expect(bumpSemver('not-a-version', 'patch')).toBeNull();
  });

  it('replaces versions without reformatting surrounding JSON', () => {
    const source = '{\n  "engines": { "tiktools": ">=0.3.3" },\n  "version": "1.0.0"\n}\n';
    expect(replaceManifestVersion(source, '1.0.1')).toBe(
      '{\n  "engines": { "tiktools": ">=0.3.3" },\n  "version": "1.0.1"\n}\n',
    );
  });

  it('rewrites only the matching version assertion', () => {
    const source = 'assert_eq!(manifest.version.to_string(), "0.1.0");\nassert_eq!(other, "0.1.0");';
    const updated = replaceVersionAssertions(source, '0.1.0', '0.2.0');
    expect(updated).toContain('manifest.version.to_string(), "0.2.0"');
    expect(updated).toContain('assert_eq!(other, "0.1.0")');
  });
});

describe('bumpPlugin over a fixture tree', () => {
  it('discovers plugins by directory scan and bumps manifest + assertions', async () => {
    await writeFixturePlugin('demo-one', 'demo.one', '1.2.3');
    await writeFixturePlugin('demo-two', 'demo.two', '0.1.0');
    const plugins = await discoverPlugins(root);
    expect(plugins.map((p) => p.dir)).toEqual(['demo-one', 'demo-two']);

    const entry = plugins[0]!;
    const result = await bumpPlugin(root, entry, '1.3.0', false);
    expect(result).toMatchObject({ from: '1.2.3', to: '1.3.0', assertionsUpdated: 1 });
    const manifest = await readFile(entry.manifestPath, 'utf8');
    expect(manifest).toContain('"version": "1.3.0"');
    const main = await readFile(join(root, 'plugins', 'demo-one', 'src', 'main.rs'), 'utf8');
    expect(main).toContain('manifest.version.to_string(), "1.3.0"');
    // The untouched plugin keeps its version.
    const other = await readFile(join(root, 'plugins', 'demo-two', 'plugin.json'), 'utf8');
    expect(other).toContain('"version": "0.1.0"');
  });

  it('dry run reports without writing', async () => {
    await writeFixturePlugin('demo-one', 'demo.one', '0.3.0');
    const [entry] = await discoverPlugins(root);
    const result = await bumpPlugin(root, entry!, '0.4.0', true);
    expect(result.assertionsUpdated).toBe(1);
    const manifest = await readFile(entry!.manifestPath, 'utf8');
    expect(manifest).toContain('"version": "0.3.0"');
  });
});
