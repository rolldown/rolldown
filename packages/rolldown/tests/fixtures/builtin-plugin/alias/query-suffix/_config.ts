import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteAliasPlugin } from 'rolldown/experimental';

export default defineTest({
  config: {
    input: './main.js',
    plugins: [
      viteAliasPlugin({
        entries: [
          {
            find: 'pkg/css/sub',
            replacement: path.join(import.meta.dirname, 'css/sub.css'),
          },
          {
            find: 'pkg/css',
            replacement: path.join(import.meta.dirname, 'css/all.css'),
          },
        ],
      }),
      {
        name: 'query-suffix',
        resolveId(id) {
          if (id.endsWith('?url')) {
            return `\0${id}`;
          }
        },
        load(id) {
          if (id.startsWith('\0')) {
            return `export default ${JSON.stringify(id.slice(1))}`;
          }
        },
      },
    ],
  },
  async afterTest() {
    await import('./assert.mjs');
  },
});
