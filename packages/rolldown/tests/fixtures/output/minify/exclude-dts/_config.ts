import * as path from 'node:path';
import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    output: {
      minify: {
        compress: true,
        mangle: true,
        codegen: true,
        mangleProps: { include: /^_/ },
      },
    },
    plugins: [
      {
        name: 'test-plugin',
        buildStart() {
          this.emitFile({
            type: 'chunk',
            id: 'main.js',
            fileName: 'main.d.ts',
          });
        },
      },
    ],
  },
  afterTest: async (output, { expect }) => {
    for (const o of output.output) {
      if (o.type !== 'chunk') {
        await expect(o.source).toMatchFileSnapshot(
          path.resolve(import.meta.dirname, 'snap', `${o.fileName}.snap`),
        );
      } else {
        await expect(o.code).toMatchFileSnapshot(
          path.resolve(import.meta.dirname, 'snap', `${o.fileName}.snap`),
        );
      }
    }
  },
});
