import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    external: /node:path/,
    output: {
      format: 'iife',
      name: 'module',
      globals: {
        'node:path': 'path',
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
