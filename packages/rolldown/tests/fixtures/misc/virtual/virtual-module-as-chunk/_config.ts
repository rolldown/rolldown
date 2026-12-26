import { defineTest } from 'rolldown-tests';
import { vi } from 'vitest';

const fn = vi.fn();
import { getOutputChunkNames } from 'rolldown-tests/utils';

export default defineTest({
  config: {
    input: ['main.js', 'entry.js'],
    plugins: [
      {
        name: 'virtual-module',
        resolveId(id) {
          if (id === '\0module') {
            return id;
          }
        },
        load(id) {
          if (id === '\0module') {
            fn();
            return `export default 'module'`;
          }
        },
      },
    ],
  },
  afterTest(output, { expect }) {
    expect(JSON.stringify(getOutputChunkNames(output), null, 2)).toMatchInlineSnapshot(`
      "[
        "entry.js",
        "main.js",
        "_module-B0JnUV0q.js"
      ]"
    `);
  },
});
