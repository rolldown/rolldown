import { describe, expect, test } from 'vitest';
import {
  editFile,
  isPullUrl,
  page,
  plantReloadMarker,
  readReloadMarker,
  waitForBuildStable,
} from '~utils';

// Each module is edited before it first runs. The edit must not reload the page: the client
// only refetches the code it may need later. The first run then gives the new code.

const cases = [
  { name: 'a CommonJS module', run: 'runCjs', file: 'cjs/dep.cjs', pulled: 'cjs/dep.cjs', node: 'cjs' },
  {
    name: 'a CommonJS module whose CommonJS importer did not run either',
    run: 'runCjsDep',
    file: 'cjs-dep/dep.cjs',
    pulled: 'cjs-dep/dep.cjs',
    node: 'cjs-dep',
  },
  { name: 'an ES module', run: 'runEsm', file: 'esm/dep.js', pulled: 'esm/dep.js', node: 'esm' },
  {
    name: 'an ES module whose ES importer did not run either',
    run: 'runEsmDep',
    file: 'esm-dep/dep.js',
    // The importer reads the bindings of the wrapper in the chunk, so it is pulled too.
    pulled: 'esm-dep/mid.js',
    node: 'esm-dep',
  },
];

/** Whether the page holds a factory of the module whose id ends with `/${file}`. */
function hasFactory(file: string): Promise<boolean> {
  return page.evaluate((file) => {
    const runtime = (globalThis as any).__rolldown_runtime__;
    return [...runtime.nums.keys()].some(
      (id: string) => id.endsWith(`/${file}`) && runtime.hasFactory(id),
    );
  }, file);
}

describe('hmr-never-run-modules', () => {
  for (const { name, run, file, pulled, node } of cases) {
    test(`${name} edited before its first require() runs the new code`, async () => {
      await waitForBuildStable();
      await plantReloadMarker();
      const pull = page.waitForResponse((response) => isPullUrl(response.url()));
      editFile(file, (code) => code.replace("'v1'", "'v2'"));
      await pull;
      await expect.poll(() => hasFactory(pulled)).toBe(true);
      expect(await readReloadMarker()).toBe('alive');

      await page.evaluate((run) => (window as any)[run](), run);
      await expect.poll(() => page.textContent(`.${node}`)).toBe('v2');
      expect(await readReloadMarker()).toBe('alive');
    });
  }
});
