import { describe, expect, test } from 'bun:test';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { sha256 } from './lib.ts';
import { decideMirror, parseMirrorArgs, verifyChecksums } from './mirror.ts';

const asset = (name: string, digest: string) => ({ name, digest });

describe('parseMirrorArgs', () => {
  test('defaults to fork -> canonical', () => {
    expect(parseMirrorArgs(['--tag', 'v1.0.0'])).toEqual({
      from: 'hernan-lc/plugins-example-tiktools',
      to: 'nglmercer/plugins-example-tiktools',
      tag: 'v1.0.0',
      dryRun: false,
      force: false,
    });
  });

  test('requires a tag and rejects unknown args', () => {
    expect(() => parseMirrorArgs([])).toThrow('--tag is required');
    expect(() => parseMirrorArgs(['--tag', 'v1', '--nope'])).toThrow('unknown argument');
  });
});

describe('decideMirror', () => {
  const source = [asset('a.plugin', 'aa'), asset('b.plugin', 'bb')];

  test('creates when the target release is absent', () => {
    expect(decideMirror(source, null, false).action).toBe('create');
  });

  test('no-ops when digests match exactly', () => {
    expect(decideMirror(source, [...source], false)).toEqual({ action: 'noop', missing: [], differing: [] });
  });

  test('uploads only the missing assets', () => {
    const plan = decideMirror(source, [asset('a.plugin', 'aa')], false);
    expect(plan.action).toBe('upload');
    expect(plan.missing).toEqual(['b.plugin']);
  });

  test('refuses differing digests unless forced', () => {
    const drifted = [asset('a.plugin', 'AA'), asset('b.plugin', 'bb')];
    expect(decideMirror(source, drifted, false).action).toBe('refuse');
    expect(decideMirror(source, drifted, true).action).toBe('recreate');
  });

  test('treats extra target assets as conflicts', () => {
    const extra = [...source, asset('extra.plugin', 'ee')];
    expect(decideMirror(source, extra, false).action).toBe('refuse');
  });
});

describe('verifyChecksums', () => {
  test('accepts matching sums and rejects tampered files', () => {
    const dir = mkdtempSync(join(tmpdir(), 'mirror-sums-'));
    try {
      const bytes = new TextEncoder().encode('archive-bytes');
      writeFileSync(join(dir, 'a.plugin'), bytes);
      const sums = `${sha256(bytes)}  a.plugin\n`;
      expect(() => verifyChecksums(dir, sums)).not.toThrow();
      writeFileSync(join(dir, 'a.plugin'), 'tampered');
      expect(() => verifyChecksums(dir, sums)).toThrow('checksum mismatch');
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
