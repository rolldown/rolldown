import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteManifestPlugin } from 'rolldown/experimental';
import { expect } from 'vitest';

// The root is the fixture directory, while the process cwd is the test runner's.
const root = path.resolve(import.meta.dirname);

export default defineTest({
  sequential: true,
  config: {
    input: 'virtual:entry',
    plugins: [
      viteManifestPlugin({
        root,
        outPath: 'manifest.json',
        keepVirtualIds: true,
        cssEntries: () => ({}),
      }),
      viteManifestPlugin({
        root,
        outPath: 'manifest-default.json',
        cssEntries: () => ({}),
      }),
      {
        name: 'virtual-entry',
        resolveId(id) {
          if (id === 'virtual:entry') return '\0virtual:entry';
        },
        load(id) {
          if (id === '\0virtual:entry') return 'export default 1';
        },
      },
    ],
  },
  async afterTest() {
    // @ts-ignore
    const manifest = await import('./dist/manifest.json');
    expect(Object.keys(manifest.default)).toEqual(['virtual:entry']);

    // @ts-ignore
    const defaultManifest = await import('./dist/manifest-default.json');
    // The depth depends on the binding's cwd, which is `/` under WASI.
    expect(Object.keys(defaultManifest.default)).toEqual([
      expect.stringMatching(/^(\.\.\/)+virtual:entry$/),
    ]);
  },
});
