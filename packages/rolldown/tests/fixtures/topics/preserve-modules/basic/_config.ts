import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    output: {
      preserveModules: true,
    },
  },
  afterTest: (output, { expect }) => {
    expect(output.output[0].fileName).toMatchInlineSnapshot(`"main.js"`);
    expect(output.output[1].fileName).toMatchInlineSnapshot(`"lib.js"`);
    expect(output.output[2].fileName).toMatchInlineSnapshot(`"src/index.js"`);
  },
});
