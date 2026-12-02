import vue from '@vitejs/plugin-vue';
import { defineConfig } from 'vite';

/**
 * Standalone build for the Local TTS plugin UI, mirroring the SonicBoom
 * layout: static assets in `ui/dist/` loaded as-is by the isolated plugin
 * WebView or the sandboxed dev iframe. Never merged into the main TikTools
 * bundle; relative base so assets resolve under `tiktools-plugin://<id>/`.
 *
 * Run: `bun x vite build --config plugins/tts/ui/vite.config.ts`
 */
export default defineConfig({
  root: import.meta.dirname,
  base: './',
  plugins: [vue()],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    chunkSizeWarningLimit: 500,
    // Stable names: the generated index.html is committed and the host
    // resolves assets by path, so a rebuild must not change filenames.
    rollupOptions: {
      output: {
        entryFileNames: 'assets/index.js',
        chunkFileNames: 'assets/[name].js',
        assetFileNames: 'assets/[name][extname]',
      },
    },
  },
  preview: {
    headers: { 'Access-Control-Allow-Origin': '*' },
  },
});
