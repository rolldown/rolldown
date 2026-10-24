import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?rolldown-source';

export default defineTest({
  config: {
    input: './main.js',
    plugins: [
      {
        // A source module with side effects, as ESM and as CommonJS.
        name: 'load-source-with-side-effects',
        load(id) {
          if (id.endsWith(`a.wasm${MARKER}`)) return 'console.log("esm loader"); export default 1;';
          if (id.endsWith(`b.wasm${MARKER}`))
            return 'console.log("cjs loader"); module.exports = 2;';
        },
      },
    ],
  },
  afterTest: (output) => {
    // Nothing reads the sources, so the code of the source modules does not run (Principle 6).
    const chunks = output.output.filter((item) => item.type === 'chunk');
    expect(chunks.map((chunk) => chunk.fileName)).toEqual(['main.js']);
    expect(chunks[0].code).not.toContain('loader');
  },
});
