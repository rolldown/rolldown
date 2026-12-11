import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

// The output's optional `mangleCache` field is set with napi_set_named_property, which runs an
// Object.prototype setter, so a throwing setter makes converting the result throw.
test.each([
  ['an Error', () => Object.assign(new Error('conversion failed'), { code: 'CONVERSION' })],
  ['a string', () => 'conversion failed'],
])('generate() rejects with %s thrown while its result is converted', async (_, makeThrown) => {
  const bundle = await rolldown({
    input: 'entry',
    logLevel: 'silent',
    plugins: [
      {
        name: 'virtual',
        resolveId: (id) => (id === 'entry' ? id : null),
        load: (id) => (id === 'entry' ? 'export const o = { _foo: 1 }; console.log(o._foo)' : null),
      },
    ],
  });
  const thrown = makeThrown();
  const options = { minify: { mangleProps: { include: /^_/ } } };
  Object.defineProperty(Object.prototype, 'mangleCache', {
    configurable: true,
    set() {
      throw thrown;
    },
  });
  try {
    await expect(bundle.generate(options)).rejects.toBe(thrown);
  } finally {
    delete (Object.prototype as { mangleCache?: unknown }).mangleCache;
  }
  // The failed conversion leaves nothing behind.
  const output = await bundle.generate(options);
  expect(output.output[0].code).toContain('console.log');
  await bundle.close();
});
