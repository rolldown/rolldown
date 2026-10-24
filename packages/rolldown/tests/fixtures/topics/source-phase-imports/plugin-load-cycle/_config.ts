import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    plugins: [
      {
        // The source module imports `x.js` back, so the two dynamic entries form a cycle.
        name: 'load-source-in-cycle',
        load(id) {
          if (id.endsWith('a.wasm?rolldown-source')) {
            return 'console.log("loader"); export default 1; export const back = () => import("./x.js");';
          }
        },
      },
    ],
    output: [{ dir: 'dist/split' }, { dir: 'dist/no-split', codeSplitting: false }],
  },
  afterTest: (outputs) => {
    // Nothing reads the source, so the cycle does not keep the source module (Principle 6).
    // Without code splitting, a kept cycle made the build panic.
    for (const output of outputs) {
      for (const chunk of output.output.filter((item) => item.type === 'chunk')) {
        expect(chunk.code).not.toContain('loader');
      }
    }
  },
});
