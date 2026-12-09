import { describe, expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import workflow from '../../.github/workflows/release.yml';

type Step = {
  name?: string;
  run?: string;
  uses?: string;
  if?: string;
  with?: Record<string, string>;
  'timeout-minutes'?: number;
};
const buildJob = (workflow as unknown as { jobs: { build: { steps: Step[]; 'timeout-minutes'?: number } } }).jobs.build;
const buildSteps = buildJob.steps;

describe('release workflow', () => {
  test('every release CLI invocation interpolates RELEASE_CLI for the active shell', () => {
    const runs = buildSteps.filter((step) => step.run?.includes('RELEASE_CLI'));
    expect(runs.length).toBeGreaterThan(0);
    for (const step of runs) {
      // Bare `$RELEASE_CLI` only expands in bash: Windows `run` steps use
      // PowerShell, where it is an undefined variable and silently becomes "".
      expect(step.run).not.toContain('$RELEASE_CLI');
      expect(step.run).toContain('${{ env.RELEASE_CLI }}');
    }
  });

  test('plugin archives are verified before they are uploaded', () => {
    const verify = buildSteps.findIndex((step) => step.name === 'Verify plugin artifacts');
    const upload = buildSteps.findIndex((step) => step.uses?.startsWith('actions/upload-artifact@'));
    expect(verify).toBeGreaterThan(-1);
    expect(upload).toBeGreaterThan(verify);
    expect(buildSteps[verify]?.run).toContain('out/*.plugin');
    expect(buildSteps[upload]?.with?.['if-no-files-found']).toBe('error');
  });

  test('the packaging job and build step are bounded below the old 90 minute limit', () => {
    const build = buildSteps.find((step) => step.name === 'Build and package plugins');
    expect(buildJob['timeout-minutes']).toBeLessThanOrEqual(30);
    expect(build?.['timeout-minutes']).toBeLessThanOrEqual(25);
    expect(buildJob['timeout-minutes'] ?? 0).toBeGreaterThan(build?.['timeout-minutes'] ?? 0);
  });

  test('ONNX Runtime distributions are cached, prefetched, and saved before compilation', () => {
    const restore = buildSteps.findIndex((step) => step.name === 'Restore ONNX Runtime cache');
    const prefetch = buildSteps.findIndex((step) => step.name === 'Prefetch ONNX Runtime binaries');
    const save = buildSteps.findIndex((step) => step.name === 'Save ONNX Runtime cache');
    const build = buildSteps.findIndex((step) => step.name === 'Build and package plugins');
    expect(restore).toBeGreaterThan(-1);
    expect(prefetch).toBeGreaterThan(restore);
    expect(save).toBeGreaterThan(prefetch);
    expect(build).toBeGreaterThan(save);

    expect(buildSteps[restore]?.uses).toContain('actions/cache/restore@');
    expect(buildSteps[save]?.uses).toContain('actions/cache/save@');
    expect(buildSteps[restore]?.with?.path).toBe('ort-dist-cache');
    expect(buildSteps[save]?.with?.path).toBe('ort-dist-cache');
    expect(buildSteps[restore]?.with?.key).toBe(buildSteps[save]?.with?.key);
    expect(buildSteps[restore]?.with?.key).toContain('plugins/**/Cargo.toml');
    expect(buildSteps[restore]?.with?.key).toContain('crates/**/Cargo.toml');
    expect(buildSteps[save]?.if).toContain('always()');
    expect(buildSteps[prefetch]?.run).toContain('prepare-ort');
    expect(buildSteps[prefetch]?.['timeout-minutes']).toBeLessThanOrEqual(10);
    expect(buildSteps.some((step) => step.with?.path?.includes('ort-runtime-cache'))).toBe(false);
  });

  test('cargo caches restore early and save even when compilation fails', () => {
    expect(buildSteps.some((step) => step.uses?.startsWith('actions/cache@'))).toBe(false);
    const build = buildSteps.findIndex((step) => step.name === 'Build and package plugins');
    for (const platform of ['Linux', 'Windows']) {
      const restore = buildSteps.findIndex((step) => step.name === `Restore cargo cache (${platform})`);
      const save = buildSteps.findIndex((step) => step.name === `Save cargo cache (${platform})`);
      expect(restore).toBeGreaterThan(-1);
      expect(build).toBeGreaterThan(restore);
      expect(save).toBeGreaterThan(build);
      expect(buildSteps[restore]?.uses).toContain('actions/cache/restore@');
      expect(buildSteps[save]?.uses).toContain('actions/cache/save@');
      expect(buildSteps[save]?.if).toContain('always()');
      expect(buildSteps[save]?.with?.path).toBe(buildSteps[restore]?.with?.path);
      expect(buildSteps[save]?.with?.key).toBe(buildSteps[restore]?.with?.key);
    }
  });

  test('Linux dependency installation includes the mold linker', () => {
    const cli = readFileSync(new URL('./cli.ts', import.meta.url), 'utf8');
    expect(cli).toMatch(/['"]mold['"]/);
  });

  test('ONNX Runtime extraction uses the checked-in Rust helper, not Python', () => {
    const cli = readFileSync(new URL('./cli.ts', import.meta.url), 'utf8');
    const workspace = readFileSync(new URL('../../Cargo.toml', import.meta.url), 'utf8');
    expect(cli).toContain('tiktools-release-ort-extract');
    expect(cli).not.toContain('extract-ort.py');
    expect(workspace).toContain('scripts/release/ort-extract');
    expect(buildSteps.some((step) => step.name === 'Set up Python')).toBe(false);
    const installRust = buildSteps.findIndex((step) => step.name === 'Install Rust');
    const msvc = buildSteps.findIndex((step) => step.name === 'Set up MSVC developer environment');
    const prefetch = buildSteps.findIndex((step) => step.name === 'Prefetch ONNX Runtime binaries');
    expect(installRust).toBeGreaterThan(-1);
    expect(msvc).toBeGreaterThan(installRust);
    expect(prefetch).toBeGreaterThan(msvc);
  });
});

describe('release workflow cross-repo publishing', () => {
  test('defaults to this repository but honors the RELEASE_REPO variable', () => {
    const parsed = workflow as unknown as {
      env: Record<string, string>;
      jobs: { publish: { env: Record<string, string>; steps: Array<{ name?: string; run?: string }> } };
    };
    expect(parsed.env.RELEASE_REPO).toContain('vars.RELEASE_REPO');
    expect(parsed.env.RELEASE_REPO).toContain('github.repository');
    expect(parsed.env.GH_TOKEN).toContain('secrets.RELEASE_REPO_TOKEN');
    const publish = parsed.jobs.publish;
    expect(publish.env.RELEASE_REPO).toContain('vars.RELEASE_REPO');
    expect(publish.env.GH_TOKEN).toContain('secrets.RELEASE_REPO_TOKEN');
    const guard = publish.steps.find((step) => step.name === 'Check publication configuration');
    expect(guard?.run).toContain('RELEASE_REPO_TOKEN');
  });
});
