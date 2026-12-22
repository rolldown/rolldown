import { defineTest } from 'rolldown-tests';

export default defineTest({
  afterTest: (output, { expect }) => {
    let code = output.output[0].code;

    expect(code).toMatchInlineSnapshot(`
      "// main.js
      $;
      angular.element;
      "
    `);
  },
});
