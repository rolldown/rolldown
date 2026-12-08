import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { PluginContext, RolldownWatcher } from 'rolldown';
import { watch } from 'rolldown';
import { sleep } from 'rolldown-tests/utils';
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
// `closeBundle` then, on its own build. Here the next build shares the bundler, so the watcher
// closes the previous build before the next one starts, and the hook can still use its build.
test('a watch event result closed after the next build started', async ({ onTestFinished }) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-late-close-'));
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
        name: 'late-close',
        buildStart() {
          build++;
        },
        closeBundle() {
          try {
            this.emitFile({ type: 'asset', fileName: `close-${build}.txt`, source: '' });
            closeBundle.push(`${build}: ${[...this.getModuleIds()].length} modules`);
          } catch (error) {
            closeBundle.push(`${build}: ${(error as Error).message}`);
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
  // The first build was closed when the second one started.
  expect(closeBundle).toEqual(['1: 1 modules']);
  await results[0].close();
  expect(closeBundle).toEqual(['1: 1 modules']);
  await results[1].close();
  expect(closeBundle).toEqual(['1: 1 modules', '2: 1 modules']);
});

test('a closeBundle hook can await watcher.close() when the watcher closes its build', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-in-close-bundle-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  let build = 0;
  const events: string[] = [];
  const watcher: RolldownWatcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'close-watcher',
        buildStart() {
          build++;
        },
        async closeBundle() {
          events.push(`closeBundle ${build}`);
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
  await expect.poll(() => events).toEqual(['closeBundle 1', 'watcher.close() resolved']);
  expect(build).toBe(1);
});

// As the Rollup CLI prints a failed `result.close()` and goes on. An `ERROR` event would say that
// the next build failed.
test('an error of a closeBundle hook that the watcher runs goes to onLog as a warning', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-error-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  let build = 0;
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
        buildStart() {
          build++;
        },
        closeBundle() {
          throw new Error(`closeBundle of build ${build} failed`);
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
  expect(logs).toEqual(['warn PLUGIN_ERROR failing-close: closeBundle of build 1 failed']);
  await watcher.close();
  expect(logs).toEqual([
    'warn PLUGIN_ERROR failing-close: closeBundle of build 1 failed',
    'warn PLUGIN_ERROR failing-close: closeBundle of build 2 failed',
  ]);
});

// Vite closes each result in `BUNDLE_END` and does not wait. The end of a slow close must not clear
// the next build, so the next build starts after it.
test('the next watch build starts after a close of the previous result ends', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-running-close-'));
  const input = path.join(cwd, 'main.js');
  const dist = path.join(cwd, 'dist');
  fs.writeFileSync(input, 'console.log(1)');
  let build = 0;
  let bundleStarts = 0;
  const order: string[] = [];
  let secondStarted!: () => void;
  const second = new Promise<void>((resolve) => (secondStarted = resolve));
  let firstClosed!: () => void;
  const first = new Promise<void>((resolve) => (firstClosed = resolve));
  const watcher = watch({
    input,
    output: { dir: dist },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'slow-close',
        buildStart() {
          build++;
          order.push(`buildStart ${build}`);
          this.emitFile({ type: 'asset', fileName: `start-${build}.txt`, source: '' });
        },
        async load() {
          if (build === 2) {
            await first;
            await sleep(50);
          }
          return null;
        },
        async closeBundle() {
          const closing = build;
          if (closing === 1) {
            await second;
            await sleep(100);
            firstClosed();
          }
          order.push(`closeBundle ${closing}`);
        },
      },
    ],
  });
  watcher.on('event', (event) => {
    if (event.code === 'BUNDLE_START' && ++bundleStarts === 2) secondStarted();
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  const closes: Promise<void>[] = [];
  await waitForBuild(watcher, (result) => closes.push(result.close()));

  const rebuilt = waitForBuild(watcher, (result) => closes.push(result.close()));
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  await Promise.all(closes);
  expect(order).toEqual(['buildStart 1', 'closeBundle 1', 'buildStart 2', 'closeBundle 2']);
  expect(fs.existsSync(path.join(dist, 'start-2.txt'))).toBe(true);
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
