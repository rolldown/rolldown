import assert from 'assert';
import('./lib.js').then((exports) => {
  assert.deepStrictEqual(Object.keys(exports), ['bar', 'default', 'foo']);
  assert.deepStrictEqual(
    { ...exports },
    {
      foo: 'foo',
      bar: 'bar',
      default: 'default',
    },
  );
});
