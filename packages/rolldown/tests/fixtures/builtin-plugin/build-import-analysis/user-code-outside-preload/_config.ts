import { defineTest } from 'rolldown-tests';
import { viteBuildImportAnalysisPlugin } from 'rolldown/experimental';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    plugins: [
      {
        name: 'replace_preload_markers',
        renderChunk(code) {
          return code.replace(/__VITE_PRELOAD__[\da-f]{32}/g, '[]');
        },
      },
      viteBuildImportAnalysisPlugin({
        // Like Vite's helper: a failed CSS preload rejects before `baseModule` runs, and a
        // rejection of `baseModule` is a preload error. A prevented error resolves to `undefined`.
        preloadCode: `export const __vitePreload = (baseModule) => {
          if (globalThis.__failPreload) return Promise.reject(new Error('preload failed'));
          if (globalThis.__preventPreloadError) return Promise.resolve();
          return baseModule().catch((err) => {
            globalThis.__preloadErrors.push(err);
            throw err;
          });
        };`,
        insertPreload: true,
        renderBuiltUrl: false,
        isRelativeBase: false,
      }),
    ],
  },
  async afterTest(output) {
    await import('./assert.mjs');
    const lib = output.output.find((item) => item.type === 'chunk' && item.name === 'lib');
    expect(lib?.type === 'chunk' && lib.code).not.toContain('unused');
  },
});
