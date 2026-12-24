import { describe, expect, test } from 'vitest';
import {
  editFile,
  page,
  plantReloadMarker,
  readReloadMarker,
  untilBrowserLogAfter,
  waitForBuildStable,
} from '~utils';

// With `lazy: false`, the chunks of the full build hold the code from before the edit. The edit
// must not reload the page, and the first `import()` after it gives the new code.

const cases = [
  { name: 'an ES module', load: 'loadEsm', file: 'dep.js', node: 'esm' },
  { name: 'a CommonJS module', load: 'loadCjs', file: 'dep-cjs.cjs', node: 'cjs' },
  { name: 'a static dep of the imported module', load: 'loadPage', file: 'leaf.js', node: 'page' },
];

describe('hmr-never-run-chunks', () => {
  // First: before any edit, an import() still loads its chunk.
  test('an import() whose chunk still loads during an edit runs its modules once', async () => {
    await waitForBuildStable();
    let releaseChunk!: () => void;
    const chunkHeld = new Promise<void>((resolve) => (releaseChunk = resolve));
    const counted = /\/counted-[\w-]+\.js$/;
    const requested = page.waitForRequest((request) => counted.test(request.url()));
    await page.route(counted, async (route) => {
      await chunkHeld;
      await route.continue();
    });
    try {
      await page.evaluate(() => {
        (window as any).firstLoad = (window as any).loadCounted();
      });
      await requested;
      // The update makes a later import() pull its module.
      await untilBrowserLogAfter(
        () => editFile('other.js', (code) => code.replace("'o1'", "'o2'")),
        /hot updated/,
      );
      await page.evaluate(() => {
        (window as any).secondLoad = (window as any).loadCounted();
        // route2.js shares shared.js with counted.js.
        (window as any).otherLoad = (window as any).loadRoute2();
      });
      releaseChunk();
      const result = await page.evaluate(async () => {
        const [first, second, other] = await Promise.all([
          (window as any).firstLoad,
          (window as any).secondLoad,
          (window as any).otherLoad,
        ]);
        return {
          sameModule: first.instance === second.instance,
          sameSharedDep: first.shared === other.shared,
          sharedRuns: (window as any).sharedRuns,
        };
      });
      expect(result).toEqual({ sameModule: true, sameSharedDep: true, sharedRuns: 1 });
    } finally {
      await page.unroute(counted);
    }
  });

  for (const { name, load, file, node } of cases) {
    test(`an import() of ${name} edited before its chunk loaded runs the new code`, async () => {
      await waitForBuildStable();
      await plantReloadMarker();
      editFile(file, (code) => code.replace("'v1'", "'v2'"));
      await waitForBuildStable();
      expect(await readReloadMarker()).toBe('alive');

      await page.evaluate((load) => (window as any)[load](), load);
      await expect.poll(() => page.textContent(`.${node}`)).toBe('v2');
      expect(await readReloadMarker()).toBe('alive');
    });
  }
});

