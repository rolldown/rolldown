import { defineTest } from 'rolldown-tests';

export default defineTest({
  config: {
    output: {
      exports: 'named',
      format: 'iife',
      name: 'module',
      extend: false,
    },
  },
  afterTest: (output, { expect }) => {
    expect(output.output[0].code).toMatchInlineSnapshot(`
      "var module = (function(exports) {
      	Object.defineProperty(exports, Symbol.toStringTag, { value: "Module" });
      	exports.main = "main";
      	return exports;
      })({});
      "
    `);
  },
});
