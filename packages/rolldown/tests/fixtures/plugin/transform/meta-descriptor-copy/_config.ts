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
          const copied = copy(meta);
          expect(copied.ast?.type).toBe('Program');
          const magicString = copied.magicString!;
          magicString.replaceAll(`'foo'`, `'bar'`);
          return { code: magicString };
        },
        renderChunk(_code, _chunk, _options, meta) {
          const copied = copy(meta);
          const magicString = copied.magicString!;
          magicString.append('\n// rendered');
          return { code: magicString };
        },
      },
    ],
  },
  afterTest(output) {
    expect(output.output[0].code).toContain('const foo = "bar"');
    expect(output.output[0].code).toContain('// rendered');
  },
});
