import * as fs from 'node:fs';
import { defineTest } from 'rolldown-tests';
import { viteImportGlobPlugin } from 'rolldown/experimental';

export default defineTest({
  config: {
    plugins: [
      viteImportGlobPlugin(),
      {
        name: 'load-raw',
        load(id: string) {
          if (id.endsWith('?raw')) {
            const content = fs.readFileSync(id.slice(0, -'?raw'.length), 'utf-8');
            return `export default ${JSON.stringify(content)}`;
          }
        },
      },
    ],
  },
  async afterTest() {
    await import('./assert.mjs');
  },
});
