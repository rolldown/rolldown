import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    treeshake: {
      commonjs: { requireUsage: true },
    },
  },
  afterTest: (output) => {
    const code = output.output[0].code;
    expect(code).toContain('lib-used');
    expect(code).not.toContain('lib-unused');
  },
});
