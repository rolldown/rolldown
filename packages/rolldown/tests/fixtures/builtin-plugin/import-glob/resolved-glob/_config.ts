import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteImportGlobPlugin } from 'rolldown/experimental';

export default defineTest({
  config: {
    input: './src/main.js',
    plugins: [viteImportGlobPlugin({ root: path.join(import.meta.dirname, 'src') })],
  },
  async afterTest() {
    await import('./assert.mjs');
  },
});
