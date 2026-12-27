import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteJsonPlugin } from 'rolldown/experimental';

let transformed: string;

export default defineTest({
  config: {
    input: 'main.js',
    plugins: [
      viteJsonPlugin({ namedExports: false, stringify: true, minify: true }),
      {
        name: 'test-plugin',
        transform(code, id) {
          if (id.endsWith('data.json')) {
            transformed = code;
          }
        },
      },
    ],
  },
  async afterTest(_output, { expect }) {
    await expect(transformed).toMatchFileSnapshot(
      path.resolve(import.meta.dirname, 'data.json.snap'),
    );
  },
});
