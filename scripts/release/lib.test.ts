import { describe, expect, test } from 'bun:test';
import {
  cargoLockPackageVersions,
  collectOrtFeatureSets,
  hostRustTarget,
  humanSize,
  ortAcceleratorFeaturesFromCargoToml,
  parseOrtDistTable,
  pluginArgs,
  releaseCreateArgs,
  renderChecksums,
  renderNotes,
  resolveTikToolsRef,
  selectOrtDistribution,
  sha256,
  validateTag,
} from './lib.ts';

const REV = 'ea60ff10a6eafb64341f851eea2f2933d13df79a';
const CARGO = `[workspace.dependencies]
tiktools-plugin-sdk = { git = "https://github.com/nglmercer/TikTools-app", rev = "${REV}" }
tiktools-plugin-api = { git = "https://github.com/nglmercer/TikTools-app", rev = "${REV}" }
`;

describe('validateTag', () => {
  test('accepts release-like tags', () => {
    expect(validateTag('v1.0.0')).toBe('v1.0.0');
    expect(validateTag('plugins-2026.11.22')).toBe('plugins-2026.11.22');
  });
  test('rejects unsafe tags', () => {
    for (const tag of ['', '-v1', 'v 1', 'v1;rm', '../x', 'a'.repeat(129)]) {
      expect(() => validateTag(tag)).toThrow();
    }
  });
});

describe('resolveTikToolsRef', () => {
  test('defaults to the rev pinned in Cargo.toml', () => {
    expect(resolveTikToolsRef(CARGO, '')).toBe(REV);
    expect(resolveTikToolsRef(CARGO, '  ')).toBe(REV);
  });
  test('prefers an explicit ref', () => {
    expect(resolveTikToolsRef(CARGO, 'main')).toBe('main');
    expect(resolveTikToolsRef('', 'release/1.2')).toBe('release/1.2');
  });
  test('fails without a pin or ref, and on unsafe refs', () => {
    expect(() => resolveTikToolsRef('', '')).toThrow();
    expect(() => resolveTikToolsRef(CARGO, 'a;b')).toThrow();
    expect(() => resolveTikToolsRef(CARGO, 'a/../b')).toThrow();
  });
});

describe('pluginArgs', () => {
  test('empty selects all', () => {
    expect(pluginArgs('')).toEqual(['--all']);
    expect(pluginArgs(' , ')).toEqual(['--all']);
  });
  test('builds one --plugin per name', () => {
    expect(pluginArgs('sonicboom, sonora')).toEqual(['--plugin', 'sonicboom', '--plugin', 'sonora']);
  });
  test('rejects unsafe names', () => {
    expect(() => pluginArgs('a;b')).toThrow();
    expect(() => pluginArgs('--all')).toThrow();
  });
});

describe('ONNX Runtime metadata and selection', () => {
  const hash = (letter: string) => letter.repeat(64);
  const linuxTarget = 'x86_64-unknown-linux-gnu';
  const windowsTarget = 'x86_64-pc-windows-msvc';
  const table = [
    'target\tfeatures\turl\thash',
    `${linuxTarget}\tnone\thttps://example.invalid/linux.tar.lzma2\t${hash('a')}`,
    `${linuxTarget}\twebgpu\thttps://example.invalid/linux-webgpu.tar.lzma2\t${hash('b')}`,
    `${windowsTarget}\tdirectml\thttps://example.invalid/windows-directml.tar.lzma2\t${hash('c')}`,
    `${windowsTarget}\twebgpu\thttps://example.invalid/windows-webgpu.tar.lzma2\t${hash('d')}`,
  ].join('\n');

  test('parses only rows for the requested target', () => {
    const rows = parseOrtDistTable(table, linuxTarget);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toMatchObject({ target: linuxTarget, features: [], hash: hash('a') });
    expect(rows[1]).toMatchObject({ features: ['webgpu'], hash: hash('b') });
  });

  test('rejects non-HTTPS URLs and malformed hashes', () => {
    expect(() => parseOrtDistTable(`${linuxTarget}\tnone\thttp://example.invalid/x\t${hash('a')}`, linuxTarget)).toThrow();
    expect(() => parseOrtDistTable(`${linuxTarget}\tnone\thttps://example.invalid/x\tabc`, linuxTarget)).toThrow();
  });

  test('reads accelerator features from inline and table dependencies', () => {
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]\nort = { version = "=2", features = ["ndarray"] }')).toEqual([]);
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]\nort = { version = "=2", features = ["ndarray", "webgpu"] }')).toEqual(['webgpu']);
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies.ort]\nversion = "=2"\nfeatures = ["ndarray", "coreml"]\n\n[dev-dependencies]')).toEqual(['coreml']);
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]\nort = "=2"')).toEqual([]);
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]')).toBeNull();
  });

  test('collects one feature set per plugin shape', () => {
    const sets = collectOrtFeatureSets([
      '[dependencies]\nort = { version = "=2", features = ["ndarray"] }',
      '[dependencies]\nort = { version = "=2", features = ["ndarray", "webgpu"] }',
      '[dependencies]\nserde = "1"',
    ]);
    expect(sets).toEqual([[], ['webgpu']]);
  });

  test('CUDA inputs select the cuda13 distribution family like ort-sys', () => {
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]\nort = { version = "=2", features = ["cuda"] }')).toEqual(['cuda13']);
    expect(ortAcceleratorFeaturesFromCargoToml('[dependencies]\nort = { version = "=2", features = ["tensorrt"] }')).toEqual(['cuda13', 'tensorrt']);
  });

  test('selects exact feature rows and mirrors the Windows directml fallback', () => {
    const rows = parseOrtDistTable(table, windowsTarget);
    expect(selectOrtDistribution(rows, []).hash).toBe(hash('c'));
    expect(selectOrtDistribution(rows, ['webgpu']).hash).toBe(hash('d'));
    expect(selectOrtDistribution(rows, ['directml']).hash).toBe(hash('c'));
    expect(selectOrtDistribution([
      { target: linuxTarget, features: ['cuda13', 'nvrtx', 'tensorrt'], url: 'https://example.invalid/cuda.tar.lzma2', hash: hash('e') },
    ], ['cuda13', 'tensorrt']).hash).toBe(hash('e'));
    expect(() => selectOrtDistribution(rows, ['coreml'])).toThrow();
    expect(() => selectOrtDistribution([], [])).toThrow();
  });

  test('reads package versions from Cargo.lock', () => {
    const lock = `[[package]]
name = "ort"
version = "2.0.0-rc.15"

[[package]]
name = "ort-sys"
version = "2.0.0-rc.15"

[[package]]
name = "other"
version = "1.0.0"
`;
    expect(cargoLockPackageVersions(lock, 'ort-sys')).toEqual(['2.0.0-rc.15']);
    expect(cargoLockPackageVersions(lock, 'missing')).toEqual([]);
  });

  test('maps supported CI hosts to Rust target triples', () => {
    expect(hostRustTarget('linux', 'x64')).toBe(linuxTarget);
    expect(hostRustTarget('win32', 'x64')).toBe(windowsTarget);
    expect(() => hostRustTarget('darwin', 'arm64')).toThrow();
  });
});

describe('release rendering', () => {
  const files = [
    { name: 'b.plugin', size: 2048, sha256: sha256(new TextEncoder().encode('b')) },
    { name: 'a.plugin', size: 10, sha256: sha256(new TextEncoder().encode('a')) },
  ];
  test('sha256 matches the known digest', () => {
    expect(sha256(new TextEncoder().encode('abc'))).toBe(
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
    );
  });
  test('checksums are sorted and sha256sum-compatible', () => {
    const lines = renderChecksums(files).trim().split('\n');
    expect(lines.map((line) => line.split('  ')[1])).toEqual(['a.plugin', 'b.plugin']);
  });
  test('humanSize', () => {
    expect(humanSize(10)).toBe('10 B');
    expect(humanSize(2048)).toBe('2.0 KiB');
    expect(humanSize(5 * 1024 * 1024)).toBe('5.0 MiB');
  });
  test('notes list every archive', () => {
    const notes = renderNotes(files, 'abcdef0123456789', REV);
    expect(notes).toContain('`abcdef0`');
    expect(notes).toContain(`\`${REV.slice(0, 12)}\``);
    expect(notes).toContain('| `a.plugin` | 10 B |');
    expect(notes).toContain('| `b.plugin` | 2.0 KiB |');
  });
  test('gh arguments', () => {
    const base = { repository: 'o/r', tag: 'v1', title: '', commit: 'c', notesFile: 'n.md', files: ['x'] };
    const plain = releaseCreateArgs({ ...base, prerelease: false, draft: false });
    expect(plain).toEqual(['release', 'create', 'v1', '--repo', 'o/r', '--target', 'c', '--title', 'v1', '--notes-file', 'n.md', 'x']);
    const flagged = releaseCreateArgs({ ...base, title: 'T', prerelease: true, draft: true });
    expect(flagged).toContain('--prerelease');
    expect(flagged).toContain('--draft');
    expect(flagged).toContain('T');
  });
});
