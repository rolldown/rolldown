import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    external: /node:path/,
    output: {
      format: 'iife',
      name: 'module',
      globals: (name: string): string => {
        if (name === 'node:path') {
          return 'path';
        }

        return '';
      },
    },
  },
  afterTest: (output, { expect }) => {
    expect(output.output[0].code).toMatchInlineSnapshot(`
      "var module = (function(node_path) {
      	return node_path.join;
      })(path);
      "
    `);
  },
});
