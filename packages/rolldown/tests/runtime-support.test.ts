import { isSingleThread, isWasiTest } from '@tests/runtime-flavor';
import { rolldown } from 'rolldown';
import { getRuntimeSupport } from 'rolldown/experimental';
import { describe, expect, test } from 'vitest';

describe('getRuntimeSupport', () => {
  test('reports the workflow support of the loaded binding', () => {
    // `dev` needs MultiThread; `watch` runs only on the native binary.
    expect(getRuntimeSupport()).toEqual({ dev: !isSingleThread, watch: !isWasiTest });
  });

  test('preserves structured plugin error metadata', async () => {
    const cause = Object.assign(new RangeError('nested plugin cause'), {
      nestedMarker: 17,
    });
    const original = Object.assign(new TypeError('plugin metadata failure'), {
      cause,
      code: 'USER_PLUGIN_CODE',
      customMarker: 'retained',
    });
    const bundle = await rolldown({
      input: 'entry',
      plugins: [
        {
          name: 'runtime-metadata-probe',
          resolveId(id) {
            if (id === 'entry') return '\0entry';
          },
          load(id) {
            if (id === '\0entry') return 'export default 1';
          },
          transform(_code, id) {
            if (id === '\0entry') throw original;
          },
        },
      ],
    });

    try {
      const failure = await bundle.generate().catch((error: unknown) => error);
      const [pluginError] = (failure as { errors?: unknown[] }).errors ?? [];
      expect(pluginError).toBe(original);
      expect(pluginError).toMatchObject({
        code: 'PLUGIN_ERROR',
        pluginCode: 'USER_PLUGIN_CODE',
        plugin: 'runtime-metadata-probe',
        hook: 'transform',
        id: '\0entry',
        customMarker: 'retained',
      });
      expect(original.stack).toContain('plugin metadata failure');
      expect(original.cause).toBe(cause);
      expect(original.cause).toMatchObject({
        name: 'RangeError',
        message: 'nested plugin cause',
        nestedMarker: 17,
      });
    } finally {
      await bundle.close();
    }
  });
});
