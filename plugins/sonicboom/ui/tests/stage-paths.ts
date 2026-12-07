import { existsSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const uiRoot = join(dirname(fileURLToPath(import.meta.url)), '..');
export const pluginRoot = join(uiRoot, '..');
export const repoRoot = join(pluginRoot, '..', '..');
export const stageParent = join(tmpdir(), 'tiktools-sonicboom-e2e-stage');

const manifest = JSON.parse(readFileSync(join(pluginRoot, 'plugin.json'), 'utf8')) as {
  id: string;
  entry: string;
};

export const pluginId = manifest.id;
export const backendEntry = manifest.entry;
export const stagedPluginRoot = join(stageParent, pluginId);

export function tiktoolsCheckout(): string {
  const candidates = process.env.TIKTOOLS_APP_DIR
    ? [process.env.TIKTOOLS_APP_DIR]
    : [join(repoRoot, '..', 'Tiktok-Live-APPv3'), join(repoRoot, '..', 'TikTools-app')];
  for (const candidate of candidates) {
    if (existsSync(join(candidate, 'crates/tiktools-plugin-devkit/Cargo.toml'))) {
      return candidate;
    }
  }
  throw new Error(
    'TikTools checkout not found; set TIKTOOLS_APP_DIR so the SonicBoom no-build UI can be staged by tiktools-plugin devkit',
  );
}

export function devkitBinary(): string {
  const configured = process.env.TIKTOOLS_DEVKIT;
  if (configured) return configured;
  return join(tiktoolsCheckout(), 'target', 'debug', 'tiktools-plugin');
}
