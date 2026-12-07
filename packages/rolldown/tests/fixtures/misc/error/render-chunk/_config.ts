import { defineTest } from 'rolldown-tests';
import { isWasiTest } from '@tests/runtime-flavor';
import { expect } from 'vitest';

export default defineTest({
  // Under the wasm binding the error arrives with a `wasm://` stack, without the `at async errorFn1` / `at errorFn2` frames asserted below.
  skip: isWasiTest,
  config: {
    plugins: [
      {
        name: 'my-plugin',
        async renderChunk() {
          await errorFn1();
        },
      },
    ],
  },
  catchError(e: any) {
    expect(e).toBeInstanceOf(Error);
    expect(e.message).toContain('my-error');
    expect(e.message).toContain('at errorFn2');
    expect(e.message).toContain('at async errorFn1');
    expect(e.errors[0]).toMatchObject({
      message: 'my-error',
      extraProp: 1234,
      code: 'PLUGIN_ERROR',
      plugin: 'my-plugin',
      hook: 'renderChunk',
    });
  },
});

async function errorFn1() {
  await Promise.resolve();
  await errorFn2();
}

async function errorFn2() {
  await Promise.resolve();
  throw Object.assign(new Error('my-error'), { extraProp: 1234 });
}
