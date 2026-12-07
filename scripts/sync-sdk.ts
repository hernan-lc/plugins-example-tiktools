/**
 * Refresh the type-only `@tiktools/plugin-ui` development surface from a
 * TikTools checkout (`TIKTOOLS_APP_DIR`, or a sibling TikTools-app /
 * Tiktok-Live-APPv3). The host owns every runtime module; this repository only
 * keeps generated declarations so editors and vue-tsc can typecheck the same
 * virtual imports the installer rewrites.
 */
import { cp, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dir, '..');
const candidates = process.env.TIKTOOLS_APP_DIR
  ? [resolve(root, process.env.TIKTOOLS_APP_DIR)]
  : [resolve(root, '../TikTools-app'), resolve(root, '../Tiktok-Live-APPv3')];
let app: string | undefined;
for (const candidate of candidates) {
  if (await stat(join(candidate, 'packages', 'plugin-ui', 'package.json')).then((info) => info.isFile(), () => false)) {
    app = candidate;
    break;
  }
}
if (!app) throw new Error('TikTools checkout not found; set TIKTOOLS_APP_DIR to its path before syncing the UI SDK types');

const source = join(app, 'packages', 'plugin-ui');
const target = join(root, 'types', 'tiktools-plugin-ui');
const pkg = JSON.parse(await readFile(join(source, 'package.json'), 'utf8')) as { version: string };
const temporary = await mkdtemp(join(tmpdir(), 'tiktools-plugin-ui-types-'));
try {
  const compiler = join(root, 'node_modules', 'typescript', 'bin', 'tsc');
  const args = [
    compiler,
    '-p', join(source, 'tsconfig.json'),
    '--declaration',
    '--emitDeclarationOnly',
    '--declarationDir', temporary,
    '--rootDir', join(source, 'src'),
    '--noEmit', 'false',
  ];
  const result = Bun.spawnSync({ cmd: [process.execPath, ...args], cwd: root, stdout: 'inherit', stderr: 'inherit' });
  if (!result.success) throw new Error(`plugin-ui declaration generation exited with code ${result.exitCode}`);

  await rm(target, { recursive: true, force: true });
  await mkdir(join(target, 'vue'), { recursive: true });
  for (const file of await readdir(temporary)) {
    if (!file.endsWith('.d.ts')) continue;
    let text = await readFile(join(temporary, file), 'utf8');
    // TypeScript preserves source-level `.ts` specifiers in declarations.
    // Extensionless specifiers resolve to the sibling declaration files under
    // bundler resolution and avoid requiring implementation files at runtime.
    text = text.replace(/(from\s+['"][./][^'"]+)\.ts(['"])/g, '$1$2');
    await writeFile(join(target, file), text, 'utf8');
  }

  await writeFile(join(target, 'vue', 'TrimSlider.vue.d.ts'), `import type { DefineComponent } from 'vue';

declare const component: DefineComponent<{
  start: number;
  duration: number;
  max?: number;
}>;

export default component;
`, 'utf8');

  const types = (file: string) => ({ types: `./${file}` });
  await writeFile(join(target, 'package.json'), `${JSON.stringify({
    name: '@tiktools/plugin-ui',
    version: pkg.version,
    description: 'Type-only development declarations for TikTools host-provided plugin UI modules',
    license: 'MIT',
    type: 'module',
    private: true,
    exports: {
      '.': types('broker.d.ts'),
      './tour': types('tour.d.ts'),
      './icons': types('icons.d.ts'),
      './jsx-runtime': types('jsx-runtime.d.ts'),
      './kit': types('kit.d.ts'),
      './guides': types('guides.d.ts'),
      './vue/TrimSlider': types('vue/TrimSlider.vue.d.ts'),
      './vue/TrimSlider.vue': types('vue/TrimSlider.vue.d.ts'),
    },
    peerDependencies: {
      vue: '>=3.4.0',
    },
  }, null, 2)}\n`, 'utf8');
  await cp(join(source, 'README.md'), join(target, 'README.md'));
} finally {
  await rm(temporary, { recursive: true, force: true });
}
console.log(`Generated type-only @tiktools/plugin-ui ${pkg.version} declarations from ${source}`);
