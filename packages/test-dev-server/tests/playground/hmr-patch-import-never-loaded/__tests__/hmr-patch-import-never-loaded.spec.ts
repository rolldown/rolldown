import { describe, expect, test } from 'vitest';
import { editFile, page, plantReloadMarker, readReloadMarker, waitForBuildStable } from '~utils';

// Covers #11300. `loader.js` self-accepts and holds `() => import('./lazy.js')`.
// `lazy.js` is in a dynamic chunk of the initial build that this tab never loads, so the
// tab holds no factory for it. After an edit to `loader.js`, the patched `load()` must
// still resolve to `lazy.js`'s exports, without a page reload.

type TestWindow = Window & {
  __load?: () => Promise<{ value: string }>;
  __lazyRuns?: number;
};

const readLazyRuns = () => page.evaluate(() => (window as TestWindow).__lazyRuns ?? 0);

describe('hmr-patch-import-never-loaded', () => {
  test('renders without loading lazy.js', async () => {
    await waitForBuildStable();
    await expect.poll(() => page.textContent('.version')).toBe('v1');
    expect(await readLazyRuns()).toBe(0);
  });

  test("the patched module's import() loads the never-loaded chunk", async () => {
    await waitForBuildStable();
    await plantReloadMarker();

    editFile('loader.js', (code) => code.replace('version = 1', 'version = 2'));
    await expect.poll(() => page.textContent('.version')).toBe('v2');
    expect(await readLazyRuns()).toBe(0);

    const result = await page.evaluate(async () => {
      try {
        const mod = await (window as TestWindow).__load!();
        return { value: mod.value };
      } catch (error) {
        return { error: String(error) };
      }
    });
    expect(result).toEqual({ value: 'lazy' });
    expect(await readLazyRuns()).toBe(1);

    // A hot update, not a reload.
    expect(await readReloadMarker()).toBe('alive');
    await waitForBuildStable();
  });
});
