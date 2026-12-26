import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    treeshake: {
      manualPureFunctions: ['styled'],
    },
    external: ['styled-components'],
  },
  afterTest: (output, { expect }) => {
    let code = output.output[0].code;

    expect(code).toMatchInlineSnapshot(`
      "import "styled-components";
      "
    `);
  },
});
