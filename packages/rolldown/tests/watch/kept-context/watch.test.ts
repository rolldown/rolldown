import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { PluginContext, RolldownWatcher } from 'rolldown';
import { watch } from 'rolldown';
import { expect, test } from 'vitest';

type WatchResult = { close(): Promise<void> };

const FINISHED =
  'This plugin context or build data can no longer be used because its build has finished';

// A watch build ends when the next one starts, so a kept context of the previous build throws
// instead of reading the data that the rebuild cleared.
test('a plugin context kept from a watch build throws in the next build', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-kept-context-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  let kept: PluginContext | undefined;
  const keep = (context: PluginContext) => {
    kept = context;
  };
  const errors: string[] = [];
  const watcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'keep-context',
        buildStart() {
          if (kept) {
            try {
              kept.getModuleIds();
            } catch (error) {
              errors.push((error as Error).message);
            }
          }
          keep(this);
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher);
  expect(kept).toBeDefined();

  const rebuilt = waitForBuild(watcher);
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  expect(errors).toEqual([FINISHED]);
});

// A watch bundler keeps the module infos across builds, so a chunking context of an earlier build
// must not read the next build's.
test('a chunking context kept from a watch build throws in the next build', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-kept-chunking-context-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  type Ctx = { getModuleInfo(id: string): { code: string | null } | null };
  let kept: Ctx | undefined;
  const seen: string[] = [];
  const watcher = watch({
    input,
    output: {
      dir: path.join(cwd, 'dist'),
      codeSplitting: {
        groups: [
          {
            name(_id, ctx) {
              kept ??= ctx;
              return null;
            },
          },
        ],
      },
    },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'use-kept-chunking-context',
        buildStart() {
          if (!kept) return;
          try {
            seen.push(String(kept.getModuleInfo(input)?.code));
          } catch (error) {
            seen.push((error as Error).message);
          }
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher);
  expect(kept).toBeDefined();

  const rebuilt = waitForBuild(watcher);
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  expect(seen).toEqual([FINISHED]);
  expect(() => kept!.getModuleInfo(input)).toThrow(FINISHED);
});

// Rollup's watcher never closes an event result itself (its CLI does), and a late close runs
// `closeBundle` then, on its own build. Here the watcher closes the previous result when the next
// build starts, if the user has not, without waiting for it. Its `closeBundle` runs once, and the
// build ends after it, so the hook can still use its context.
test('a watch event result closed after the next build started', async ({ onTestFinished }) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-late-close-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  const closeBundle: string[] = [];
  const results: WatchResult[] = [];
  const watcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'late-close',
        closeBundle() {
          try {
            this.getModuleIds();
            closeBundle.push('closeBundle');
          } catch (error) {
            closeBundle.push((error as Error).message);
          }
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher, (result) => results.push(result));
  expect(closeBundle).toEqual([]);

  const rebuilt = waitForBuild(watcher, (result) => results.push(result));
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  // The watcher closed the first result when the second build started.
  await expect.poll(() => closeBundle).toEqual(['closeBundle']);
  await results[0].close();
  expect(closeBundle).toEqual(['closeBundle']);
  await results[1].close();
  expect(closeBundle).toEqual(['closeBundle', 'closeBundle']);
});

// The next build does not wait for the close that the watcher runs, so the hook does not block it.
test('a closeBundle hook can await watcher.close() when the watcher closes its result', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-in-close-bundle-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  const events: string[] = [];
  const watcher: RolldownWatcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'close-watcher',
        async closeBundle() {
          events.push('closeBundle');
          await watcher.close();
          events.push('watcher.close() resolved');
        },
      },
    ],
  });
  const closed = new Promise<void>((resolve) => watcher.on('close', () => resolve()));
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher, () => {});

  fs.writeFileSync(input, 'console.log(2)');
  await closed;
  await expect.poll(() => events.includes('watcher.close() resolved')).toBe(true);
  expect(events[0]).toBe('closeBundle');
});

// As the Rollup CLI prints a failed `result.close()` and goes on. An `ERROR` event would say that
// the next build failed.
test('an error of a closeBundle hook that the watcher runs goes to onLog as a warning', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-error-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  const logs: string[] = [];
  const watcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    onLog(level, log) {
      logs.push(`${level} ${log.code} ${log.plugin}: ${log.message}`);
    },
    plugins: [
      {
        name: 'failing-close',
        closeBundle() {
          throw new Error('closeBundle failed');
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher, () => {});

  const rebuilt = waitForBuild(watcher, () => {});
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  // The watcher closed the first result on its own task when the second build started.
  const warning = 'warn PLUGIN_ERROR failing-close: closeBundle failed';
  await expect.poll(() => logs).toEqual([warning]);
  await watcher.close();
  expect(logs).toEqual([warning, warning]);
});

// As in Rollup, a close during a running close returns at once, so the hook does not wait for itself.
test('a closeBundle hook can await the close of its own result', async ({ onTestFinished }) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-own-result-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  let build = 0;
  const closeBundle: string[] = [];
  const results: WatchResult[] = [];
  const watcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'close-own-result',
        buildStart() {
          build++;
        },
        async closeBundle() {
          const closing = build;
          await results[closing - 1].close();
          closeBundle.push(`${closing} closed`);
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher, (result) => results.push(result));

  const rebuilt = waitForBuild(watcher, (result) => results.push(result));
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  expect(closeBundle).toEqual(['1 closed']);
  await results[1].close();
  expect(closeBundle).toEqual(['1 closed', '2 closed']);
});

/** Waits for the next build. Its result is closed, or given to `keep`. */
function waitForBuild(
  watcher: RolldownWatcher,
  keep?: (result: WatchResult) => void,
): Promise<void> {
  return new Promise((resolve, reject) => {
    watcher.on('event', async function listener(event) {
      if (event.code === 'BUNDLE_END' || event.code === 'ERROR') {
        watcher.off('event', listener);
        if (keep) keep(event.result);
        else await event.result.close();
        if (event.code === 'ERROR') reject(event.error);
        else resolve();
      }
    });
  });
}
