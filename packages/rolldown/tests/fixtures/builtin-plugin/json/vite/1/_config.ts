import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteJsonPlugin } from 'rolldown/experimental';

const transformed = new Map<string, string>();

export default defineTest({
  config: {
    input: 'main.js',
    plugins: [
      viteJsonPlugin({ namedExports: true, stringify: 'auto' }),
      {
        name: 'test-plugin',
        transform(code, id) {
          if (id.endsWith('.json')) {
            transformed.set(path.basename(id), code);
          }
        },
      },
    ],
  },
  async afterTest(_output, { expect }) {
    for (const [name, code] of transformed) {
      await expect(code).toMatchFileSnapshot(path.resolve(import.meta.dirname, `${name}.snap`));
    }
  },
});
