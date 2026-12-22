import nodePath from 'node:path';
import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    transform: {
      define: {
        'process.env.NODE_ENV': '"production"',
      },
    },
    external: ['node:assert'],
  },
  async afterTest(output, { expect }) {
    await expect(output.output[0].code).toMatchFileSnapshot(
      nodePath.join(import.meta.dirname, 'output.snap'),
    );
  },
});
