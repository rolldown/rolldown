import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// Vite passes plugins a copy of the hook's `meta` made from its property descriptors. The lazy
// `magicString` and `ast` must be own properties, so the copy keeps them.
const copy = <T extends object>(meta: T): T =>
  Object.defineProperties({}, Object.getOwnPropertyDescriptors(meta)) as T;

export default defineTest({
  config: {
    input: 'main.js',
    plugins: [
      {
        name: 'meta-descriptor-copy',
        transform(_code, id, meta) {
          if (!id.endsWith('main.js')) return;
          expect(Object.keys({ ...meta })).toEqual(['moduleType', 'rawId', 'attributes', 'phase']);
          const copied = copy(meta);
          expect(copied.ast?.type).toBe('Program');
          expect(copied.ast).toBe(meta.ast);
          const magicString = copied.magicString!;
          expect(meta.magicString).toBe(magicString);
          magicString.replaceAll(`'foo'`, `'bar'`);
          return { code: magicString };
        },
      },
    ],
  },
  afterTest(output) {
    expect(output.output[0].code).toContain('const foo = "bar"');
  },
});
