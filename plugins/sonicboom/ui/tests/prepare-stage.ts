/** Stages SonicBoom exactly as the host does so e2e exercises install-time SFC output. */

import { chmodSync, existsSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { backendEntry, devkitBinary, pluginRoot, stageParent, stagedPluginRoot, tiktoolsCheckout } from './stage-paths.ts';

const entryPath = join(pluginRoot, backendEntry);
let temporaryEntry = false;
if (!existsSync(entryPath)) {
  mkdirSync(join(entryPath, '..'), { recursive: true });
  writeFileSync(entryPath, '#!/bin/sh\nexit 0\n');
  chmodSync(entryPath, 0o755);
  temporaryEntry = true;
}

try {
  rmSync(stageParent, { recursive: true, force: true });
  mkdirSync(stageParent, { recursive: true });
  const result = Bun.spawnSync({
    cmd: [devkitBinary(), 'dev', 'stage', pluginRoot, '--into', stageParent],
    cwd: tiktoolsCheckout(),
    stdout: 'inherit',
    stderr: 'inherit',
  });
  if (result.exitCode !== 0) process.exit(result.exitCode);
  if (!existsSync(join(stagedPluginRoot, '.devcache', 'sfc', 'ui', 'src', 'App.vue.js'))) {
    throw new Error(`staged SonicBoom is missing its compiled App component in ${stagedPluginRoot}`);
  }
} finally {
  if (temporaryEntry) rmSync(entryPath, { force: true });
}
