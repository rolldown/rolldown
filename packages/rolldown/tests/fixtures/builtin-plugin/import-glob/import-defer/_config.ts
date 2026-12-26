import path from 'node:path';
import { rolldown } from 'rolldown';
import { viteImportGlobPlugin } from 'rolldown/experimental';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    experimental: { importDefer: true },
    plugins: [viteImportGlobPlugin()],
  },
  async afterTest() {
    await import('./assert.mjs');

    // `eager: true` + `phase: 'defer'` cannot emit `import defer { named }` (invalid JS syntax).
    const invalidBuild = await rolldown({
      input: 'virtual:invalid-defer-glob',
      plugins: [
        {
          name: 'virtual-entry',
          resolveId(id) {
            if (id === 'virtual:invalid-defer-glob') return id;
          },
          load(id) {
            if (id === 'virtual:invalid-defer-glob') {
              return `export const x = import.meta.glob('/pages/*.js', { eager: true, phase: 'defer', import: 'value' });`;
            }
          },
        },
        viteImportGlobPlugin({ root: path.resolve(import.meta.dirname) }),
      ],
    });
    await expect(invalidBuild.generate()).rejects.toThrow(
      /phase: "defer".*eager: true.*named `import`/,
    );
    await invalidBuild.close();
  },
});
