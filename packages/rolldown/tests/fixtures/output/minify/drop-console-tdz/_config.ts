import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    output: {
      minify: { compress: { dropConsole: true } },
    },
  },
  afterTest: async (output) => {
    expect(output.output[0].code).not.toContain('unexpected');
    expect(output.output[0].code).not.toContain('console.log');
    await import('./assert.mjs');
  },
});
