import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    output: {
      postBanner: () => '',
      postFooter: () => '',
    },
  },
  afterTest: (output) => {
    expect(output.output[0].code).not.toMatch(/^\n|\n\n$/);
  },
});
