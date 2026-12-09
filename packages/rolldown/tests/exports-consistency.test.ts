import { describe, expect, test } from 'vitest';
import pkg from '../package.json';
import browserPkg from '../../browser/package.json';
import workerdPkg from '../../workerd/package.json';

describe('package.json exports consistency', () => {
  test('publishConfig.exports keys match exports keys', () => {
    const exportsKeys = Object.keys(pkg.exports).sort();
    const publishExportsKeys = Object.keys(pkg.publishConfig.exports).sort();

    expect(exportsKeys).toStrictEqual(publishExportsKeys);
  });

  test('browser package.json exports keys match normal package exports keys', () => {
    const exportsKeys = Object.keys(browserPkg.exports).sort();
    const publishExportsKeys = Object.keys(pkg.publishConfig.exports).sort();

    expect(exportsKeys).toStrictEqual(publishExportsKeys);
  });

  test('workerd package.json exports the managed-instance API and its wasm', () => {
    expect(workerdPkg.exports).toStrictEqual({
      '.': {
        types: './dist/workerd.d.mts',
        workerd: './dist/workerd.browser.mjs',
        browser: './dist/workerd.browser.mjs',
        default: './dist/workerd.mjs',
      },
      './wasm': {
        types: './dist/workerd-wasm.d.ts',
        workerd: './dist/rolldown-binding.wasm32-wasip1.wasm',
        default: './dist/rolldown-binding.wasm32-wasip1.wasm',
      },
      './package.json': './package.json',
    });
  });
});
