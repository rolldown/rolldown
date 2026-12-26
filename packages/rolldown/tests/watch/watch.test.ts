import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import type { ModuleInfo, OutputOptions, RolldownWatcher, WatchOptions } from 'rolldown';
import { rolldown, watch as _watch } from 'rolldown';
import { viteTransformPlugin } from 'rolldown/experimental';
import { esmExternalRequirePlugin } from 'rolldown/plugins';
import { sleep } from 'rolldown-tests/utils';
import { test, vi } from 'vitest';

const TEST_RETRY = 3;
const TEST_TIMEOUT = 60_000;

// Wrap watch() to inject usePolling for CI stability.
// PollWatcher uses whole-second mtime comparison, so file edits
// must use editFile() to ensure mtime crosses a second boundary.
function watch(input: WatchOptions | WatchOptions[]) {
  const options = Array.isArray(input) ? input : [input];
  for (const opt of options) {
    const existing = opt.watch && typeof opt.watch === 'object' ? opt.watch : {};
    opt.watch = {
      ...existing,
      watcher: { usePolling: true, pollInterval: 50, ...existing.watcher },
    };
  }
  return _watch(Array.isArray(input) ? options : options[0]);
}

// Write a file with a 1s sleep beforehand to ensure the PollWatcher's
// whole-second mtime comparison detects the change.
async function editFile(filePath: string, content: string) {
  await sleep(1000);
  fs.writeFileSync(filePath, content);
}

// Delete a file with a 1s sleep beforehand (same mtime-boundary reason).
async function deleteFile(filePath: string) {
  await sleep(1000);
  fs.unlinkSync(filePath);
}

test.concurrent(
  'watch',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const foo = path.join(dir, 'foo.js');
    fs.writeFileSync(foo, 'export const foo = 1');
    fs.writeFileSync(input, `import './foo.js'; console.log(1)`);

    const watchChangeUpdateFn = vi.fn();
    const watchChangeCreateFn = vi.fn();
    const watchChangeDeleteFn = vi.fn();
    const closeWatcherFn = vi.fn();
    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'test watchChange',
          watchChange(id, event) {
            // The macos emit create event when the file is changed, not sure the reason,
            // so here only check the update event
            if (event.event === 'update') {
              watchChangeUpdateFn();
              expect(id).toBe(input);
            }
            if (event.event === 'create') {
              watchChangeCreateFn();
              expect(id).toBe(foo);
            }
            if (event.event === 'delete') {
              watchChangeDeleteFn();
              expect(id).toBe(foo);
            }
          },
        },
        {
          name: 'test closeWatcher',
          closeWatcher() {
            closeWatcherFn();
          },
        },
      ],
    });

    let errored = false;
    try {
      // should run build once
      await waitBuildFinished(watcher);

      // Test update event
      await editFile(input, `import './foo.js'; console.log(2)`);
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(2)');
      // The different platform maybe emit multiple events
      expect(watchChangeUpdateFn).toBeCalled();

      // Test delete event
      await deleteFile(foo);
      await expect.poll(() => watchChangeDeleteFn).toBeCalled();

      // Test create event
      await editFile(foo, 'export const foo = 2');
      await expect.poll(() => watchChangeCreateFn).toBeCalled();
    } catch (e) {
      errored = true;
      throw e;
    } finally {
      await watcher.close();
      if (!errored) {
        expect(closeWatcherFn).toBeCalledTimes(1);
      }
    }
  },
);

test.concurrent(
  'watch refreshes the chunk import map when the chunk graph changes',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir, outputDir } = createTestInputAndOutput(
      'watch-chunk-import-map',
      retryCount,
      'import("./first.js").then(console.log);',
    );
    fs.writeFileSync(path.join(dir, 'first.js'), 'export default 1;');
    fs.writeFileSync(path.join(dir, 'second.js'), 'export default 2;');
    const watcher = watch({
      input,
      experimental: { chunkImportMap: true },
      output: { dir: outputDir, chunkFileNames: '[name]-[hash].js' },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    function expectChunkImport(name: string) {
      const { imports } = JSON.parse(
        fs.readFileSync(path.join(outputDir, 'importmap.json'), 'utf-8'),
      );
      expect(Object.keys(imports)).toEqual([expect.stringMatching(new RegExp(`^/${name}-`))]);
      const [alias] = Object.keys(imports);
      expect(fs.readFileSync(output, 'utf-8')).toContain(`.${alias}`);
      expect(fs.existsSync(path.join(outputDir, imports[alias]))).toBe(true);
    }

    await waitBuildFinished(watcher);
    expectChunkImport('first');

    const rebuilt = waitBuildFinished(watcher);
    await editFile(input, 'import("./second.js").then(console.log);');
    await rebuilt;
    expectChunkImport('second');
  },
);

test.concurrent(
  'watch files after scan stage',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-files-after-scan', retryCount);
    // Ensure file mtime is in a previous second so PollWatcher detects the renderStart write
    await sleep(1000);
    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'test',
          renderStart() {
            fs.writeFileSync(input, 'console.log(2)');
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    // should run build once
    await waitBuildFinished(watcher);

    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(2)');
  },
);

test.concurrent(
  'watch close',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-close', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      input,
      output: { file: output },
    });
    await waitBuildFinished(watcher);

    await watcher.close();
    // edit file
    fs.writeFileSync(input, 'console.log(3)');
    // The watcher is closed, so the output file should not be updated
    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');
  },
);

// https://github.com/rolldown/rolldown/issues/9462
test.concurrent(
  'watcher.close() can be awaited inside an event callback',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-close-inside-event', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const closeWatcherFn = vi.fn();
    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'test closeWatcher',
          async closeWatcher() {
            await sleep(10);
            closeWatcherFn();
          },
        },
      ],
    });

    const closeFn = vi.fn();
    watcher.on('close', async () => {
      // Closing again from the close listener must remain re-entrant as well.
      await watcher.close();
      closeFn();
    });

    const events: string[] = [];
    await new Promise<void>((resolve, reject) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code !== 'BUNDLE_END') return;

        try {
          await event.result.close();
          await watcher.close();

          // close() must not resolve after merely queueing the request. All cleanup and the close
          // event are complete before its promise settles.
          expect(closeWatcherFn).toHaveBeenCalledTimes(1);
          expect(closeFn).toHaveBeenCalledTimes(1);
          expect(events).not.toContain('END');
          resolve();
        } catch (error) {
          reject(error);
        }
      });
    });
  },
);

test.concurrent(
  'watch event',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput('watch-event', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      input,
      output: { dir: outputDir },
      watch: {
        buildDelay: 50,
      },
    });

    const closeFn = vi.fn();
    let errored = false;
    try {
      const events: any[] = [];
      watcher.on('event', (event) => {
        if (event.code === 'BUNDLE_END') {
          expect(event.output).toEqual([outputDir]);
          expect(event.duration).toBeTypeOf('number');
          events.push({ code: 'BUNDLE_END' });
        } else {
          events.push(event);
        }
      });
      const restartFn = vi.fn();
      watcher.on('restart', restartFn);
      watcher.on('close', closeFn);
      const changeFn = vi.fn();
      watcher.on('change', (id, event) => {
        // The macos emit create event when the file is changed, not sure the reason,
        // so here only check the update event
        if (event.event === 'update') {
          changeFn();
          expect(id).toBe(input);
        }
      });

      // test first build event
      await expect
        .poll(() => events)
        .toEqual([
          { code: 'START' },
          { code: 'BUNDLE_START' },
          { code: 'BUNDLE_END' },
          { code: 'END' },
        ]);

      // edit file
      events.length = 0;
      await editFile(input, 'console.log(3)');
      // Note: The different platform maybe emit multiple events
      await expect
        .poll(() => events)
        .toEqual([
          { code: 'START' },
          { code: 'BUNDLE_START' },
          { code: 'BUNDLE_END' },
          { code: 'END' },
        ]);
      expect(restartFn).toBeCalled();
      expect(changeFn).toBeCalled();
    } catch (e) {
      errored = true;
      throw e;
    } finally {
      await watcher.close();
      if (!errored) {
        // the listener is called with async
        await expect.poll(() => closeFn).toBeCalled();
      }
    }
  },
);

test.concurrent(
  'watch event off',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput('watch-event-off', retryCount);
    const watcher = watch({
      input,
      output: { dir: outputDir },
      watch: {
        buildDelay: 50,
      },
    });
    const eventFn = vi.fn();
    watcher.on('event', eventFn);
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);
    expect(eventFn).toHaveBeenCalled();

    eventFn.mockClear();
    watcher.off('event', eventFn);

    await editFile(input, 'console.log(12)');
    await waitBuildFinished(watcher);
    expect(eventFn).not.toHaveBeenCalled();
  },
);

test.concurrent(
  'watch BUNDLE_END event result.close() + closeBundle',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-event-close-closeBundle',
      retryCount,
    );
    const closeBundleFn = vi.fn();
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'test',
          closeBundle: closeBundleFn,
        },
      ],
    });
    watcher.on('event', async (event) => {
      if (event.code === 'BUNDLE_END') {
        await event.result.close();
      }
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);

    expect(closeBundleFn).toBeCalledTimes(1);

    // The `result.close` could be call multiply times.
    await editFile(input, 'console.log(3)');
    await waitBuildFinished(watcher);
    expect(closeBundleFn).toBeCalledTimes(2);
  },
);

test.concurrent(
  'watch ERROR event result.close() + closeBundle',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-event-ERROR-close-closeBundle',
      retryCount,
    );
    const closeBundleFn = vi.fn();
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'test',
          buildStart() {
            throw new Error('test error');
          },
          closeBundle: closeBundleFn,
        },
      ],
    });
    let resolveResultClosed!: (closing: Promise<void>) => void;
    const resultClosed = new Promise<void>((resolve) => (resolveResultClosed = resolve));
    watcher.on('event', async (event) => {
      if (event.code === 'ERROR') {
        const closing = event.result.close();
        resolveResultClosed(closing);
        await closing;
      }
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await resultClosed;
    expect(closeBundleFn).toBeCalledTimes(1);
  },
);

test.concurrent.for(['result.close()', 'watcher.close()'] as const)(
  'watch transform error runs closeBundle once per build with %s',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async (closeWith, { task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-transform-error-close-bundle',
      retryCount,
    );
    let build = 0;
    const closeCalls: number[] = [];
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'test',
          buildStart() {
            build++;
          },
          transform(_code, id) {
            if (id === input && build === 2) throw new Error('transform failed');
          },
          closeBundle() {
            closeCalls.push(build);
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let resolveFirstResultClosed!: (closing: Promise<void>) => void;
    const firstResultClosed = new Promise<void>((resolve) => (resolveFirstResultClosed = resolve));
    let resolveErrorHandled!: (error: Promise<Error>) => void;
    const errorHandled = new Promise<Error>((resolve) => (resolveErrorHandled = resolve));
    watcher.on('event', async (event) => {
      if (event.code === 'BUNDLE_END') {
        const closing = event.result.close();
        resolveFirstResultClosed(closing);
        await closing;
      } else if (event.code === 'ERROR') {
        const closing = closeWith === 'result.close()' ? event.result.close() : Promise.resolve();
        resolveErrorHandled(closing.then(() => event.error));
        await closing;
      }
    });

    await firstResultClosed;
    await editFile(input, 'console.log(2)');
    expect((await errorHandled).message).toContain('transform failed');
    if (closeWith === 'watcher.close()') await watcher.close();
    expect(closeCalls).toEqual([1, 2]);
  },
);

test.concurrent(
  'watch ERROR reports the build error and result.close() runs later closeBundle hooks after a hook fails',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-rejecting-close-bundle',
      retryCount,
    );
    const closeCalls: [string, boolean][] = [];
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'first',
          transform() {
            throw new Error('transform failed');
          },
          closeBundle(error) {
            closeCalls.push(['first', Boolean(error)]);
            if (error) throw new Error('closeBundle failed');
          },
        },
        {
          name: 'second',
          closeBundle(error) {
            closeCalls.push(['second', Boolean(error)]);
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let resolveErrorHandled!: (error: Promise<Error>) => void;
    const errorHandled = new Promise<Error>((resolve) => (resolveErrorHandled = resolve));
    watcher.on('event', async (event) => {
      if (event.code === 'ERROR') {
        const closing = event.result.close();
        resolveErrorHandled(closing.then(() => event.error));
        await closing;
      }
    });

    expect((await errorHandled).message).toContain('transform failed');
    expect(closeCalls).toEqual([
      ['first', true],
      ['first', false],
      ['second', false],
    ]);
  },
);

// Vite closes each result in `BUNDLE_END` and does not await it. The end of a close must not clear
// the state that the driver shares with the next build, such as its emitted files.
test.concurrent(
  'watch keeps the emitted files of a rebuild when the previous result close ends during it',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-late-result-close',
      retryCount,
    );
    let build = 0;
    const order: string[] = [];
    let resolveRebuildStarted!: () => void;
    const rebuildStarted = new Promise<void>((resolve) => (resolveRebuildStarted = resolve));
    let resolveFirstClosed!: () => void;
    const firstClosed = new Promise<void>((resolve) => (resolveFirstClosed = resolve));
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'slow-close',
          buildStart() {
            build++;
            order.push(`buildStart ${build}`);
            this.emitFile({ type: 'asset', fileName: `start-${build}.txt`, source: '' });
          },
          async load() {
            // The first close ends during this build.
            if (build === 2) {
              await firstClosed;
              await sleep(50);
            }
            return null;
          },
          async closeBundle() {
            const closing = build;
            if (closing === 1) {
              await rebuildStarted;
              await sleep(100);
            }
            order.push(`closeBundle ${closing}`);
            if (closing === 1) resolveFirstClosed();
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let bundleStarts = 0;
    const closes: Promise<void>[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_START' && ++bundleStarts === 2) resolveRebuildStarted();
      if (event.code === 'BUNDLE_END') closes.push(event.result.close());
    });
    await waitBuildFinished(watcher);
    const rebuilt = waitBuildFinished(watcher);
    await editFile(input, 'console.log(2)');
    await rebuilt;
    await Promise.all(closes);
    expect(order).toEqual(['buildStart 1', 'buildStart 2', 'closeBundle 1', 'closeBundle 2']);
    expect(fs.existsSync(path.join(outputDir, 'start-2.txt'))).toBe(true);
  },
);

// A rebuild does not wait for the close of the previous result, as in Rollup.
test.concurrent(
  'watch rebuilds while a closeBundle of the previous result waits for the rebuild',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-close-bundle-waits-for-rebuild',
      retryCount,
    );
    let build = 0;
    const order: string[] = [];
    let resolveRebuilt!: () => void;
    const rebuiltSignal = new Promise<void>((resolve) => (resolveRebuilt = resolve));
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'wait-for-rebuild',
          buildStart() {
            build++;
          },
          async closeBundle() {
            const closing = build;
            if (closing === 1) await rebuiltSignal;
            order.push(`closeBundle ${closing}`);
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let bundleEnds = 0;
    const closes: Promise<void>[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END') {
        if (++bundleEnds === 2) {
          order.push('rebuilt');
          resolveRebuilt();
        }
        closes.push(event.result.close());
      }
    });
    await waitBuildFinished(watcher);
    const rebuilt = waitBuildFinished(watcher);
    await editFile(input, 'console.log(2)');
    await rebuilt;
    await Promise.all(closes);
    expect(order).toEqual(['rebuilt', 'closeBundle 1', 'closeBundle 2']);
  },
);

test.concurrent(
  'watch BUNDLE_END event output + "file" option',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-event-file-output', retryCount);
    const watcher = watch({
      input,
      output: { file: output },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    // A throwing listener is only logged, so assert outside it.
    const outputs: (readonly string[])[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END') outputs.push(event.output);
    });

    await expect.poll(() => outputs).toEqual([[output]]);
  },
);

test.concurrent(
  'watch event avoid deadlock #2806',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput(
      'watch-event-avoid-dead-lock',
      retryCount,
    );
    const watcher = watch({
      input,
      output: { file: output },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const testFn = vi.fn();
    let listening = false;
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END' && !listening) {
        listening = true;
        // shouldn't deadlock
        watcher.on('event', (innerEvent) => {
          if (innerEvent.code === 'BUNDLE_END') {
            testFn();
          }
        });
      }
    });

    await waitBuildFinished(watcher);

    await editFile(input, 'console.log(2)');
    await expect.poll(() => testFn).toBeCalled();
  },
);

test.concurrent(
  'watch skipWrite',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-skipWrite', retryCount);
    const watcher = watch({
      input,
      output: { file: output },
      watch: {
        skipWrite: true,
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);

    expect(fs.existsSync(output)).toBe(false);
  },
);

test.concurrent(
  'watch BUNDLE_END event result.generate() and write()',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, dir } = createTestInputAndOutput(
      'watch-event-result-generate',
      retryCount,
      `export const value = 42; console.log(value);`,
    );
    const watcher = watch({
      input,
      watch: {
        skipWrite: true,
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let resultDone:
      | Promise<{ generatedCode: string; writtenCode: string; writtenFile: string }>
      | undefined;
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END') {
        resultDone = (async () => {
          const generated = await event.result.generate({});
          const writtenFile = path.join(dir, 'generated.js');
          const written = await event.result.write({ file: writtenFile });
          await event.result.close();
          return {
            generatedCode: generated.output[0].code,
            writtenCode: written.output[0].code,
            writtenFile,
          };
        })();
      }
    });

    await waitBuildFinished(watcher);
    await expect.poll(() => resultDone).toBeDefined();
    const result = await resultDone!;
    expect(result.generatedCode).toContain('console.log(');
    expect(result.writtenCode).toContain('console.log(');
    expect(fs.readFileSync(result.writtenFile, 'utf8')).toContain('console.log(');
  },
);

test.concurrent(
  '#5260',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('issue-5260', retryCount, {
      'main.js': `import './foo.js'`,
      'foo.js': `console.log('foo')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      cwd,
      input: 'main.js',
      watch: {
        buildDelay: 50,
      },
      experimental: {
        incrementalBuild: true,
      },
    });
    onTestFinished(async () => await watcher.close());
    await waitBuildFinished(watcher);

    watcher.clear('event');

    await editFile(path.join(cwd, 'main.js'), `import('./foo.js')`);

    await waitBuildFinished(watcher);
  },
);

test.concurrent(
  'incremental-watch-modify-entry-module',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles(
      'incremental-watch-modify-entry-module',
      retryCount,
      {
        'main.js': `
import {a} from './foo.js'
console.log(a)
`,
        'foo.js': `export const a = 10000`,
      },
    );
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      cwd,
      input: 'main.js',
      watch: {
        buildDelay: 50,
      },
      experimental: {
        incrementalBuild: true,
      },
    });
    onTestFinished(async () => await watcher.close());
    await waitBuildFinished(watcher);

    watcher.clear('event');
    expect(fs.readdirSync(path.join(cwd, 'dist'))).toHaveLength(1);

    await editFile(
      path.join(cwd, 'main.js'),
      `
import {a} from './foo.js'
console.log(a + 1000)
`,
    );

    await waitBuildFinished(watcher);
    expect(fs.readdirSync(path.join(cwd, 'dist'))).toHaveLength(1);
  },
);

test.concurrent(
  'chunking module-info cache refreshes incoming edges in incremental builds',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const { dir: cwd } = createTestWithMultiFiles(
      'chunking-module-info-cache',
      task.result?.retryCount ?? 0,
      {
        'main.js': `import './dep.js'; console.log('main')`,
        'dep.js': `console.log('dep')`,
      },
    );
    const main = path.join(cwd, 'main.js');
    const dep = path.join(cwd, 'dep.js');
    let latestInfo: ModuleInfo | undefined;
    const watcher = watch({
      cwd,
      input: 'main.js',
      experimental: { incrementalBuild: true },
      output: {
        codeSplitting: {
          groups: [
            {
              name(_id, context) {
                latestInfo = context.getModuleInfo(dep)!;
                expect(context.getModuleInfo(dep)).toBe(latestInfo);
                return null;
              },
            },
          ],
        },
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);
    const firstInfo = latestInfo!;
    expect(firstInfo.importers).toEqual([main]);
    expect(firstInfo.dynamicImporters).toEqual([]);

    watcher.clear('event');
    await editFile(main, `import('./dep.js'); console.log('main')`);
    await waitBuildFinished(watcher);
    expect(latestInfo === firstInfo).toBe(false);
    expect(latestInfo!.importers).toEqual([]);
    expect(latestInfo!.dynamicImporters).toEqual([main]);
  },
);

test.concurrent(
  'watch sync ast of newly added ast',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('sync-ast-of-newly-added-modules', retryCount, {
      'main.js': `import ('./d1.js').then(console.log)`,
      'd1.js': `export const a = 1`,
      'd2.js': `export const b = 2`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      cwd,
      input: 'main.js',
      watch: {
        buildDelay: 50,
      },
      experimental: {
        incrementalBuild: true,
      },
    });
    onTestFinished(async () => await watcher.close());
    await waitBuildFinished(watcher);

    watcher.clear('event');

    await editFile(
      path.join(cwd, 'main.js'),
      `import ('./d1.js').then(console.log);import ('./d2.js').then(console.log)`,
    );

    await waitBuildFinished(watcher);
  },
);

test.concurrent(
  'watch buildDelay',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-buildDelay', retryCount);
    // The poller only sees a change on its next scan, so two edits can reach the watcher up to
    // one poll interval (plus the scan itself) apart. `buildDelay` must cover that gap, or
    // whether the edits share one rebuild is a race between the next scan and the delay.
    const pollInterval = 50;
    let invalidations = 0;
    const invalidationWaiters: Array<() => void> = [];
    const nextInvalidation = () =>
      new Promise<void>((resolve) => {
        invalidationWaiters.push(resolve);
      });
    const watcher = watch({
      input,
      output: { file: output },
      watch: {
        buildDelay: pollInterval * 10,
        // The second edit lands right after the first one is seen, possibly within the same mtime
        // second, so detect it by content rather than by mtime alone.
        watcher: { usePolling: true, pollInterval, compareContentsForPolling: true },
        onInvalidate: () => {
          invalidations++;
          invalidationWaiters.shift()?.();
        },
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);

    // Records how many edits the watcher had seen when each rebuild started.
    const invalidationsAtRestart: number[] = [];
    watcher.on('restart', () => {
      invalidationsAtRestart.push(invalidations);
    });
    const rebuilt = waitBuildFinished(watcher);

    // Sleep to ensure mtime crosses second boundary from initial creation
    await sleep(1000);
    // Make the second edit only after the watcher has seen the first, so the two edits always
    // arrive as separate changes and the rebuild has to wait out `buildDelay` to batch them.
    const firstSeen = nextInvalidation();
    fs.writeFileSync(input, 'console.log(4)');
    await firstSeen;
    const secondSeen = nextInvalidation();
    fs.writeFileSync(input, 'console.log(5)');
    await secondSeen;

    await rebuilt;
    expect(fs.readFileSync(output, 'utf-8')).toContain('console.log(5)');
    // One rebuild, started after both edits were seen.
    expect(invalidationsAtRestart).toEqual([2]);
  },
);

test.concurrent(
  'PluginContext addWatchFile',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('addWatchFile', retryCount);
    const { input: foo, dir: fooDir } = createTestInputAndOutput('addWatchFile-foo', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
        fs.rmSync(fooDir, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'test',
          buildStart() {
            this.addWatchFile(foo);
          },
        },
      ],
    });
    onTestFinished(async () => await watcher.close());

    await waitBuildFinished(watcher);

    const changeFn = vi.fn();
    watcher.on('change', (id, event) => {
      // The macos emit create event when the file is changed, not sure the reason,
      // so here only check the update event
      if (event.event === 'update') {
        changeFn();
        expect(id).toBe(foo);
      }
    });

    // edit file
    await editFile(foo, 'console.log(2)\n');
    await expect.poll(() => changeFn).toBeCalled();
  },
);

test.concurrent(
  'PluginContext addWatchFile with a directory',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('addWatchFile-dir', retryCount, {
      'main.js': `console.log(1)`,
    });
    const watchedDir = path.join(cwd, 'content');
    const nestedFile = path.join(watchedDir, 'nested', 'data.txt');
    fs.mkdirSync(path.dirname(nestedFile), { recursive: true });
    fs.writeFileSync(nestedFile, '1');

    const watcher = watch({
      cwd,
      input: 'main.js',
      output: { dir: path.join(cwd, 'dist') },
      plugins: [
        {
          name: 'test',
          buildStart() {
            this.addWatchFile(watchedDir);
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);

    const changedIds: string[] = [];
    watcher.on('change', (id) => {
      changedIds.push(id);
    });
    let rebuilds = 0;
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END') rebuilds++;
    });

    await editFile(nestedFile, '2');
    await expect.poll(() => changedIds, { timeout: 10_000 }).toContain(nestedFile);
    await expect.poll(() => rebuilds, { timeout: 10_000 }).toBeGreaterThan(0);

    // the backends report a moved-in directory, not its files; the files are still the change
    const outsideTree = path.join(cwd, 'outside-tree');
    const movedFile = path.join(watchedDir, 'tree', 'deep', 'data.txt');
    fs.mkdirSync(path.join(outsideTree, 'deep'), { recursive: true });
    fs.writeFileSync(path.join(outsideTree, 'deep', 'data.txt'), '1');
    fs.renameSync(outsideTree, path.join(watchedDir, 'tree'));
    await expect.poll(() => changedIds, { timeout: 10_000 }).toContain(movedFile);

    const createdFile = path.join(watchedDir, 'created', 'data.txt');
    fs.mkdirSync(path.dirname(createdFile));
    await editFile(createdFile, '1');
    await expect.poll(() => changedIds, { timeout: 10_000 }).toContain(createdFile);
  },
);

test.concurrent(
  'watch include/exclude',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('include-exclude', retryCount);
    const watcher = watch({
      input,
      output: { file: output },
      watch: {
        exclude: 'main.js',
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await waitBuildFinished(watcher);

    // edit file
    await editFile(input, 'console.log(2)');
    // The input is excluded, so the output file should not be updated
    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');
  },
);

test.concurrent(
  'watch onInvalidate',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('on-invalidate', retryCount);

    const onInvalidateFn = vi.fn();
    const watcher = watch({
      input,
      output: { file: output },
      watch: {
        onInvalidate: (id) => {
          expect(id).toBe(input);
          onInvalidateFn(id);
        },
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await waitBuildFinished(watcher);

    // edit file
    await editFile(input, 'console.log(2)');

    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(2)');
    expect(onInvalidateFn).toBeCalled();
  },
);

test.concurrent(
  'error handling',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    // first build error, the watching could be work with recover error
    const { input, output, dir } = createTestInputAndOutput(
      'error-handling',
      retryCount,
      'conso le.log(1)',
    );

    const watcher = watch({
      input,
      output: { file: output },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const errors: string[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'ERROR') {
        errors.push(event.error.message);
      }
    });
    // First build should error
    await expect.poll(() => errors.length).toBe(1);
    expect(errors[0]).toContain('PARSE_ERROR');

    await editFile(input, 'console.log(2)');
    await waitBuildFinished(watcher);

    // failed again
    await editFile(input, 'conso le.log(1)');
    // The different platform maybe emit multiple events
    await expect.poll(() => errors.length).toBeGreaterThan(0);
    expect(errors[0]).toContain('PARSE_ERROR');

    // It should be working if the changes are fixed error
    await editFile(input, 'console.log(3)');
    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(3)');
  },
);

test.concurrent(
  'error handling + plugin error',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput(
      'error-handling-plugin-error',
      retryCount,
    );
    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'test',
          transform() {
            this.error('plugin error');
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const errors: string[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'ERROR') {
        errors.push(event.error.message);
      }
    });
    // First build should error
    // the revert change maybe emit the change event caused it failed
    await expect.poll(() => errors.length).toBe(1);
    expect(errors[0]).toContain('plugin error');

    errors.length = 0;
    await editFile(input, 'console.log(2)');
    // The different platform maybe emit multiple events
    await expect.poll(() => errors.length).toBeGreaterThan(0);
    expect(errors[0]).toContain('plugin error');
  },
);

test.concurrent(
  'watch multiply options',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, outputDir, dir } = createTestInputAndOutput(
      'watch-multiply-options',
      retryCount,
    );
    const {
      input: foo,
      outputDir: fooOutputDir,
      dir: fooDir,
    } = createTestInputAndOutput('watch-multiply-options-foo', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
        fs.rmSync(fooDir, { recursive: true, force: true });
      }
    });
    const watcher = watch([
      {
        input,
        output: { dir: outputDir },
      },
      {
        input: foo,
        output: { dir: fooOutputDir },
      },
    ]);
    onTestFinished(async () => await watcher.close());

    const events: string[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'BUNDLE_END') {
        events.push(event.output[0]);
      }
    });

    // here should using waitBuildFinished to wait the build finished, because the `input` could be finished before `foo`
    // await waitBuildFinished(watcher)
    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');

    await editFile(input, 'console.log(2)');
    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(2)');
    // Only the input corresponding bundler is rebuild
    expect(events[0]).toEqual(outputDir);
  },
);

test.concurrent(
  'each config uses its own watcher options',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, outputDir, dir } = createTestInputAndOutput(
      'watch-own-watcher-options',
      retryCount,
    );
    const fastOutputDir = path.join(dir, 'dist-fast');
    const fastOutput = path.join(fastOutputDir, 'main.js');
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    // Both configs watch `input`. The first polls every 10 minutes, the second every 50ms.
    const watcher = watch([
      {
        input,
        output: { dir: outputDir },
        watch: { watcher: { pollInterval: 600_000 } },
      },
      {
        input,
        output: { dir: fastOutputDir },
      },
    ]);
    onTestFinished(async () => await watcher.close());

    await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');
    await expect.poll(() => fs.readFileSync(fastOutput, 'utf-8')).toContain('console.log(1)');
    await editFile(input, 'console.log(2)');
    await expect.poll(() => fs.readFileSync(fastOutput, 'utf-8')).toContain('console.log(2)');
    await sleep(500);
    expect(fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');
  },
);

if (process.platform === 'win32') {
  test.concurrent(
    'watch linux path at windows #4385',
    { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
    async ({ task, expect, onTestFinished }) => {
      const retryCount = task.result?.retryCount ?? 0;
      const { input, output, dir } = createTestInputAndOutput(
        'watch-linux-path-at-windows',
        retryCount,
      );
      const watcher = watch({
        input,
        output: { file: output },
        plugins: [
          {
            name: 'test',
            resolveId() {
              return input.replace(/\\/g, '/');
            },
          },
        ],
      });
      onTestFinished(async () => {
        await watcher.close();
        if (!process.env.CI) {
          fs.rmSync(dir, { recursive: true, force: true });
        }
      });
      // should run build once
      await waitBuildFinished(watcher);

      // edit file
      await editFile(input, 'console.log(2)');
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).toContain('console.log(2)');
    },
  );
}

test.concurrent(
  'watch close immediately',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-close-immediately', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      input,
      output: { file: output },
    });
    const eventFn = vi.fn();
    const closeFn = vi.fn();
    watcher.on('event', eventFn);
    watcher.on('close', closeFn);

    await watcher.close();
    expect(closeFn).toHaveBeenCalledTimes(1);
    expect(eventFn).not.toHaveBeenCalled();
    expect(fs.existsSync(output)).toBe(false);
  },
);

test.concurrent(
  'ids of existing files loaded via load hook should be watched',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watchFiles-load-hook', retryCount, {
      'main.js': `import './loaded.js'`,
      'loaded.js': `console.log('on disk')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });

    const bundle = await rolldown({
      cwd,
      input: 'main.js',
      plugins: [
        {
          name: 'test-load',
          load(id) {
            if (id.endsWith('loaded.js')) {
              return `console.log('from load hook')`;
            }
          },
        },
      ],
    });
    await bundle.generate();
    const watchFiles = await bundle.watchFiles;
    await bundle.close();

    const normalized = watchFiles.map((f) => f.replace(/\\/g, '/'));
    const dir = path.basename(cwd);
    expect(normalized).toContainEqual(expect.stringContaining(`${dir}/main.js`));
    expect(normalized).toContainEqual(expect.stringContaining(`${dir}/loaded.js`));
  },
);

test.concurrent(
  'virtual, query and missing ids loaded via load hook should not be watched',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watchFiles-load-hook-not-file', retryCount, {
      'main.js': `import 'virtual:mod'; import './note.txt?raw'; import './missing.js';`,
      // Exists, so the test also shows that the query is not cut off to watch `note.txt`.
      'note.txt': 'note',
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });

    const ids: Record<string, string> = {
      'virtual:mod': '\0virtual:mod',
      './note.txt?raw': `${path.join(cwd, 'note.txt')}?raw`,
      './missing.js': path.join(cwd, 'missing.js'),
    };
    const loaded: string[] = [];
    const bundle = await rolldown({
      cwd,
      input: 'main.js',
      plugins: [
        {
          name: 'test-load',
          resolveId(source) {
            return ids[source];
          },
          load(id) {
            if (Object.values(ids).includes(id)) {
              loaded.push(id);
              return `console.log(${JSON.stringify(id)})`;
            }
          },
        },
      ],
    });
    await bundle.generate();
    const watchFiles = await bundle.watchFiles;
    await bundle.close();

    expect(loaded.sort()).toEqual(Object.values(ids).sort());
    const normalized = watchFiles.map((f) => f.replace(/\\/g, '/'));
    expect(normalized).toEqual([expect.stringContaining(`${path.basename(cwd)}/main.js`)]);
  },
);

test.concurrent(
  'watch rebuilds when a file loaded via load hook changes',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watch-load-hook-file', retryCount, {
      'main.js': `import note from './note.txt';\nconsole.log(note);\n`,
      'note.txt': 'NOTE-v1',
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const note = path.join(cwd, 'note.txt');
    const output = path.join(cwd, 'dist/main.js');

    const watcher = watch({
      cwd,
      input: 'main.js',
      output: { file: output },
      plugins: [
        {
          name: 'txt',
          load(id) {
            if (id.endsWith('.txt')) {
              return `export default ${JSON.stringify(fs.readFileSync(id, 'utf8'))};`;
            }
          },
        },
      ],
    });
    try {
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).toContain('NOTE-v1');

      await editFile(note, 'NOTE-v2');
      await expect
        .poll(() => fs.readFileSync(output, 'utf-8'), { timeout: 10_000 })
        .toContain('NOTE-v2');
    } finally {
      await watcher.close();
    }
  },
);
test.concurrent(
  'the originalFileName of an emitted asset should be watched',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watchFiles-original-file-name', retryCount, {
      'main.js': `console.log('main')`,
      'relative.txt': 'relative',
      'absolute.txt': 'absolute',
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });

    const bundle = await rolldown({
      cwd,
      input: 'main.js',
      plugins: [
        {
          name: 'test-emit',
          buildStart() {
            this.emitFile({ type: 'asset', originalFileName: 'relative.txt', source: 'a' });
            this.emitFile({
              type: 'asset',
              originalFileName: path.join(cwd, 'absolute.txt'),
              source: 'b',
            });
            // An empty name names no file, so `cwd` itself must not be watched. The JS API drops
            // the name before it reaches Rust.
            this.emitFile({ type: 'asset', originalFileName: '', source: 'c' });
          },
        },
      ],
    });
    await bundle.generate();
    const watchFiles = await bundle.watchFiles;
    await bundle.close();

    const normalized = watchFiles.map((f) => f.replace(/\\/g, '/'));
    const dir = path.basename(cwd);
    expect(normalized).toContainEqual(expect.stringContaining(`${dir}/relative.txt`));
    expect(normalized).toContainEqual(expect.stringContaining(`${dir}/absolute.txt`));
    expect(normalized).not.toContainEqual(expect.stringMatching(new RegExp(`${dir}/?$`)));
  },
);

test.concurrent(
  'watch rebuilds when the originalFileName of an emitted asset changes',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watch-original-file-name', retryCount, {
      'main.js': `import url from './logo.txt?url';\nconsole.log(url);\n`,
      'logo.txt': 'LOGO-v1',
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const logo = path.join(cwd, 'logo.txt');
    const outDir = path.join(cwd, 'dist');
    const assetsText = () =>
      fs.existsSync(outDir)
        ? fs
            .readdirSync(outDir, { recursive: true, encoding: 'utf-8' })
            .filter((f) => f.endsWith('.txt'))
            .map((f) => fs.readFileSync(path.join(outDir, f), 'utf-8'))
            .join('\n')
        : '';

    // The shape of Vite's `vite:asset` for `?url`: the module id has a query, so the module is not
    // watched, and the asset names its source file relative to the root.
    const watcher = watch({
      cwd,
      input: 'main.js',
      output: { dir: outDir },
      plugins: [
        {
          name: 'url',
          resolveId(source) {
            if (source === './logo.txt?url') return `${logo}?url`;
          },
          load(id) {
            if (id !== `${logo}?url`) return;
            const referenceId = this.emitFile({
              type: 'asset',
              name: 'logo.txt',
              originalFileName: 'logo.txt',
              source: fs.readFileSync(logo, 'utf-8'),
            });
            return `export default import.meta.ROLLUP_FILE_URL_${referenceId};`;
          },
        },
      ],
    });
    try {
      await waitBuildFinished(watcher);
      expect(assetsText()).toContain('LOGO-v1');

      await editFile(logo, 'LOGO-v2');
      await expect.poll(assetsText, { timeout: 10_000 }).toContain('LOGO-v2');
    } finally {
      await watcher.close();
    }
  },
);

test.concurrent(
  'ids loaded by file read should be watched',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watchFiles-file-read', retryCount, {
      'main.js': `import './dep.js'`,
      'dep.js': `console.log('dep')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });

    const bundle = await rolldown({ cwd, input: 'main.js' });
    await bundle.generate();
    const watchFiles = await bundle.watchFiles;
    await bundle.close();

    const normalized = watchFiles.map((f) => f.replace(/\\/g, '/'));
    expect(normalized).toContainEqual(expect.stringContaining('main.js'));
    expect(normalized).toContainEqual(expect.stringContaining('dep.js'));
  },
);

test.concurrent(
  'ids added via addWatchFile should be watched',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('watchFiles-addWatchFile', retryCount, {
      'main.js': `console.log('hello')`,
      'external.txt': 'some data',
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const externalFile = path.join(cwd, 'external.txt');

    const bundle = await rolldown({
      cwd,
      input: 'main.js',
      plugins: [
        {
          name: 'test-addWatchFile',
          buildStart() {
            this.addWatchFile(externalFile);
          },
        },
      ],
    });
    await bundle.generate();
    const watchFiles = await bundle.watchFiles;
    await bundle.close();

    const normalized = watchFiles.map((f) => f.replace(/\\/g, '/'));
    expect(normalized).toContainEqual(expect.stringContaining('main.js'));
    expect(normalized).toContainEqual(expect.stringContaining('external.txt'));
  },
);

test.concurrent(
  'watch import non-existing file then create it',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('import-non-existing-then-create', retryCount, {
      'main.js': `console.log('main')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      cwd,
      input: 'main.js',
      output: { dir: path.join(cwd, 'dist') },
    });
    onTestFinished(async () => await watcher.close());
    await waitBuildFinished(watcher);

    // Edit main.js to import a non-existing file — should cause an error
    const errors: string[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'ERROR') {
        errors.push(event.error.message);
      }
    });
    await editFile(path.join(cwd, 'main.js'), `import { foo } from './foo.js'\nconsole.log(foo)`);
    await expect.poll(() => errors.length).toBeGreaterThan(0);

    // Create the missing file, then do a noop edit to main.js to trigger rebuild
    // (the missing file's directory is not auto-watched, so we need to touch a watched file)
    await editFile(path.join(cwd, 'foo.js'), `export const foo = 'added'`);
    await editFile(path.join(cwd, 'main.js'), `import { foo } from './foo.js'\nconsole.log(foo)`);
    await waitBuildFinished(watcher);

    const output = path.join(cwd, 'dist', 'main.js');
    expect(fs.readFileSync(output, 'utf-8')).toContain('added');
  },
);

test.concurrent(
  'watch import non-existing file then rename to it',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir: cwd } = createTestWithMultiFiles('import-non-existing-then-rename', retryCount, {
      'main.js': `console.log('main')`,
      'bar.js': `export const foo = 'renamed'`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(cwd, { recursive: true, force: true });
      }
    });
    const watcher = watch({
      cwd,
      input: 'main.js',
      output: { dir: path.join(cwd, 'dist') },
    });
    onTestFinished(async () => await watcher.close());
    await waitBuildFinished(watcher);

    // Edit main.js to import a non-existing file — should cause an error
    const errors: string[] = [];
    watcher.on('event', (event) => {
      if (event.code === 'ERROR') {
        errors.push(event.error.message);
      }
    });
    await editFile(path.join(cwd, 'main.js'), `import { foo } from './foo.js'\nconsole.log(foo)`);
    await expect.poll(() => errors.length).toBeGreaterThan(0);

    // Rename bar.js to foo.js, then do a noop edit to main.js to trigger rebuild
    // (the missing file's directory is not auto-watched, so we need to touch a watched file)
    await sleep(1000);
    fs.renameSync(path.join(cwd, 'bar.js'), path.join(cwd, 'foo.js'));
    await editFile(path.join(cwd, 'main.js'), `import { foo } from './foo.js'\nconsole.log(foo)`);
    await waitBuildFinished(watcher);

    const output = path.join(cwd, 'dist', 'main.js');
    expect(fs.readFileSync(output, 'utf-8')).toContain('renamed');
  },
);

// https://github.com/rolldown/rolldown/issues/8892
test.concurrent(
  'watch should emit circular dependency warnings',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-circular-warning', retryCount, {
      'main.js': `import { a } from './a.js'\nconsole.log(a)`,
      'a.js': `import { b } from './b.js'\nexport const a = b`,
      'b.js': `import { a } from './a.js'\nexport const b = a`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const onLogFn = vi.fn();
    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist') },
      checks: { circularDependency: true },
      plugins: [
        {
          name: 'test-circular-warning',
          onLog(_level, log) {
            if (log.code === 'CIRCULAR_DEPENDENCY') {
              onLogFn();
            }
          },
        },
      ],
    });
    onTestFinished(async () => await watcher.close());

    // Initial build should emit the circular dependency warning
    await waitBuildFinished(watcher);
    expect(onLogFn).toBeCalled();

    // Rebuild should also emit the warning
    onLogFn.mockClear();
    await editFile(path.join(dir, 'a.js'), `import { b } from './b.js'\nexport const a = b + 1`);
    await waitBuildFinished(watcher);
    expect(onLogFn).toBeCalled();
  },
);

// https://github.com/rolldown/rolldown/issues/12472
test.concurrent(
  'watch should emit the warnings of each failed and successful build once',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-failed-build-warning', retryCount, {
      'main.js': `'use client'\nimport { foo } from './dep.js'\nconsole.log(foo)`,
      'dep.js': `export const bar = 1`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    let codes: (string | undefined)[] = [];
    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist') },
      plugins: [{ name: 'node-resolve' }],
      onLog(_level, log) {
        codes.push(log.code);
      },
    });
    onTestFinished(async () => await watcher.close());
    watcher.on('event', (event) => {
      if (event.code === 'START') codes = [];
    });

    await expect(waitBuildFinished(watcher)).rejects.toThrow('MISSING_EXPORT');
    expect(codes).toStrictEqual(['MODULE_LEVEL_DIRECTIVE', 'PREFER_BUILTIN_FEATURE']);

    await editFile(path.join(dir, 'dep.js'), `export const foo = 1`);
    await waitBuildFinished(watcher);
    expect(codes).toStrictEqual(['MODULE_LEVEL_DIRECTIVE']);

    await editFile(path.join(dir, 'dep.js'), `export const bar = 2`);
    await expect(waitBuildFinished(watcher)).rejects.toThrow('MISSING_EXPORT');
    expect(codes).toStrictEqual(['MODULE_LEVEL_DIRECTIVE']);
  },
);

test.concurrent(
  'watch should preserve plugin attribution in sourcemap warnings',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-sourcemap-warning-plugin', retryCount, {
      'main.js': `console.log('main')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const pluginName = 'test-sourcemap-plugin';
    const onLogFn = vi.fn();
    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist'), sourcemap: true },
      plugins: [
        {
          name: pluginName,
          transform(code) {
            return { code: code + '\n// touched\n' };
          },
        },
      ],
      onLog(_level, log) {
        if (log.code === 'SOURCEMAP_BROKEN') {
          onLogFn(log.plugin);
        }
      },
    });
    onTestFinished(async () => await watcher.close());

    await waitBuildFinished(watcher);
    expect(onLogFn).toHaveBeenCalledWith(pluginName);
  },
);

test.concurrent(
  'watch should fail when onLog rejects a warning',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-circular-warning-error', retryCount, {
      'main.js': `import { a } from './a.js'\nconsole.log(a)`,
      'a.js': `import { b } from './b.js'\nexport const a = b`,
      'b.js': `import { a } from './a.js'\nexport const b = a`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist') },
      checks: { circularDependency: true },
      plugins: [
        {
          name: 'reject-circular-warning',
          onLog(_level, log) {
            if (log.code === 'CIRCULAR_DEPENDENCY') {
              throw new Error('reject circular dependency');
            }
          },
        },
      ],
    });
    onTestFinished(async () => await watcher.close());

    await expect(waitBuildFinished(watcher)).rejects.toThrow('reject circular dependency');
  },
);

// https://github.com/rolldown/rolldown/issues/9922
test.concurrent(
  'watch should fail when onLog rejects a native plugin warning',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-native-plugin-warning-error', retryCount, {
      'main.js': `const ext = require('ext');\nconsole.log(ext);`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const buildEndFn = vi.fn();
    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist') },
      external: ['ext'],
      plugins: [
        esmExternalRequirePlugin({ external: ['ext'] }),
        {
          name: 'observe-build-end',
          buildEnd(error) {
            buildEndFn(error?.message);
          },
        },
      ],
      onLog(_level, log) {
        if (log.message.includes('duplicate external')) {
          throw new Error('convert log to error');
        }
      },
    });
    onTestFinished(async () => await watcher.close());

    await expect(waitBuildFinished(watcher)).rejects.toThrow('convert log to error');
    expect(buildEndFn).toHaveBeenCalledWith(expect.stringContaining('convert log to error'));
    expect(fs.existsSync(path.join(dir, 'dist'))).toBe(false);
  },
);

// https://github.com/rolldown/rolldown/issues/8912
test.concurrent(
  'watch should not emit false FILE_NAME_CONFLICT on rebuild',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-filename-conflict', retryCount, {
      'main.js': `console.log('hello')`,
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const filenameConflictFn = vi.fn();
    const watcher = watch({
      input: path.join(dir, 'main.js'),
      output: { dir: path.join(dir, 'dist') },
      onwarn(warning) {
        if (warning.code === 'FILE_NAME_CONFLICT') {
          filenameConflictFn();
        }
      },
      plugins: [
        {
          name: 'emit-asset',
          buildStart() {
            this.emitFile({
              type: 'asset',
              source: fs.readFileSync(path.join(dir, 'main.js'), 'utf8'),
              fileName: 'extra.txt',
            });
          },
        },
      ],
    });
    onTestFinished(async () => await watcher.close());

    // Initial build should NOT emit FILE_NAME_CONFLICT
    await waitBuildFinished(watcher);
    expect(filenameConflictFn).not.toBeCalled();

    // Rebuild with changed asset content should also NOT emit FILE_NAME_CONFLICT
    filenameConflictFn.mockClear();
    await editFile(path.join(dir, 'main.js'), `console.log('updated')`);
    await waitBuildFinished(watcher);
    expect(filenameConflictFn).not.toBeCalled();
    expect(fs.readFileSync(path.join(dir, 'dist', 'extra.txt'), 'utf8')).toBe(
      `console.log('updated')`,
    );
  },
);

// The `watch` wrapper above forces polling, so this is the only test in this file on the
// native backend. It checks the output, not the event kind, because macOS FSEvents may
// report an in-place write as `create`.
test.concurrent(
  'native watcher (usePolling: false) rebuilds on file change',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-native', retryCount);
    const watcher = _watch({
      input,
      output: { file: output },
      watch: { watcher: { usePolling: false } },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    await waitBuildFinished(watcher);
    expect(fs.readFileSync(output, 'utf-8')).toContain('console.log(1)');
    await editFile(input, 'console.log(2)');
    await expect
      .poll(() => fs.readFileSync(output, 'utf-8'), { timeout: 10_000 })
      .toContain('console.log(2)');
  },
);

test('warns about the deprecated inline chunks option once per output', async ({ expect }) => {
  const { input, outputDir, dir } = createTestInputAndOutput('watch-inline-chunks-deprecation', 0);
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  const warnings = () =>
    warn.mock.calls.filter(
      ([message]) =>
        typeof message === 'string' &&
        message.includes('output.codeSplitting.experimentalInlineCommonChunks'),
    );
  const watcher = watch({
    input,
    preserveEntrySignatures: false,
    watch: { skipWrite: true },
    output: ['first', 'second'].map((name) => ({
      dir: path.join(outputDir, name),
      codeSplitting: { experimentalInlineCommonChunks: { maxSize: 1024 } },
    })),
  });
  let completed = 0;
  watcher.on('event', async (event) => {
    if (event.code === 'BUNDLE_END') await event.result.close();
    if (event.code === 'END') completed++;
  });
  try {
    await expect.poll(() => completed).toBe(1);
    expect(warnings()).toHaveLength(2);
    await editFile(input, 'console.log(2)');
    await expect.poll(() => completed).toBeGreaterThanOrEqual(2);
    expect(warnings()).toHaveLength(2);
  } finally {
    warn.mockRestore();
    await watcher.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

function createTestInputAndOutput(testLabel: string, retryCount: number, content?: string) {
  const uniqueId = crypto.randomUUID().slice(0, 8);
  const dirname = `${testLabel}-${uniqueId}-retry${retryCount}`;
  const dir = path.join(import.meta.dirname, 'temp', dirname);
  fs.mkdirSync(dir, { recursive: true });
  const input = path.join(dir, 'main.js');
  fs.writeFileSync(input, content || 'console.log(1)');
  const outputDir = path.join(dir, 'dist');
  const output = path.join(outputDir, 'main.js');
  return { input, output, dir, outputDir };
}

function createTestWithMultiFiles(
  testLabel: string,
  retryCount: number,
  files: Record<string, string>,
) {
  const uniqueId = crypto.randomUUID().slice(0, 8);
  const dirname = `${testLabel}-${uniqueId}-retry${retryCount}`;
  const dir = path.join(import.meta.dirname, 'temp', dirname);
  fs.mkdirSync(dir, { recursive: true });
  for (const [fileName, content] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, fileName), content);
  }
  return { dir };
}

async function waitBuildFinished(watcher: RolldownWatcher, updateFn?: () => void) {
  return new Promise<void>((resolve, reject) => {
    let listened = false;
    watcher.on('event', (event) => {
      if (listened) return;

      if (event.code === 'BUNDLE_END') {
        listened = true;
        resolve();
      } else if (event.code === 'ERROR') {
        listened = true;
        reject(event.error);
      }
    });
    updateFn && updateFn();
  });
}

// https://github.com/rolldown/rolldown/issues/9598
test.concurrent(
  'rebuild when tsconfig changes (auto-discovery)',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-tsconfig-auto', retryCount, {
      'main.ts': 'export class Foo { bar = 1 }',
      'tsconfig.json': JSON.stringify({
        compilerOptions: { target: 'ESNext', useDefineForClassFields: false },
      }),
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const output = path.join(dir, 'dist', 'main.js');

    const watcher = watch({
      input: path.join(dir, 'main.ts'),
      cwd: dir,
      tsconfig: true,
      output: { file: output },
    });

    try {
      await waitBuildFinished(watcher);
      // useDefineForClassFields: false compiles the field to a constructor assignment
      expect(fs.readFileSync(output, 'utf-8')).toContain('this.bar = 1');

      // Changing only the tsconfig must trigger a rebuild that uses the new options
      await editFile(
        path.join(dir, 'tsconfig.json'),
        JSON.stringify({
          compilerOptions: { target: 'ESNext', useDefineForClassFields: true },
        }),
      );
      // useDefineForClassFields: true keeps the field declaration in the class body
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).not.toContain('this.bar = 1');
      expect(fs.readFileSync(output, 'utf-8')).toContain('bar = 1');
    } finally {
      await watcher.close();
    }
  },
);

// https://github.com/rolldown/rolldown/issues/9598
test.concurrent(
  'rebuild when tsconfig changes (manual path)',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-tsconfig-manual', retryCount, {
      'main.ts': 'export class Foo { bar = 1 }',
      'tsconfig.build.json': JSON.stringify({
        compilerOptions: { target: 'ESNext', useDefineForClassFields: false },
      }),
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const output = path.join(dir, 'dist', 'main.js');

    const watcher = watch({
      input: path.join(dir, 'main.ts'),
      cwd: dir,
      tsconfig: './tsconfig.build.json',
      output: { file: output },
    });

    try {
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).toContain('this.bar = 1');

      await editFile(
        path.join(dir, 'tsconfig.build.json'),
        JSON.stringify({
          compilerOptions: { target: 'ESNext', useDefineForClassFields: true },
        }),
      );
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).not.toContain('this.bar = 1');
      expect(fs.readFileSync(output, 'utf-8')).toContain('bar = 1');
    } finally {
      await watcher.close();
    }
  },
);

// https://github.com/rolldown/rolldown/issues/9598
test.concurrent(
  'rebuild when an extended tsconfig changes',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-tsconfig-extends', retryCount, {
      'main.ts': 'export class Foo { bar = 1 }',
      'tsconfig.json': JSON.stringify({ extends: './tsconfig.base.json' }),
      'tsconfig.base.json': JSON.stringify({ extends: './tsconfig.root.json' }),
      'tsconfig.root.json': JSON.stringify({
        compilerOptions: { target: 'ESNext', useDefineForClassFields: false },
      }),
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const output = path.join(dir, 'dist', 'main.js');

    const watcher = watch({
      input: path.join(dir, 'main.ts'),
      cwd: dir,
      tsconfig: true,
      output: { file: output },
    });

    try {
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).toContain('this.bar = 1');

      await editFile(
        path.join(dir, 'tsconfig.root.json'),
        JSON.stringify({
          compilerOptions: { target: 'ESNext', useDefineForClassFields: true },
        }),
      );
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).not.toContain('this.bar = 1');
      expect(fs.readFileSync(output, 'utf-8')).toContain('bar = 1');
    } finally {
      await watcher.close();
    }
  },
);

test.concurrent(
  'rebuild when tsconfig changes (viteTransformPlugin)',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { dir } = createTestWithMultiFiles('watch-tsconfig-vite-transform', retryCount, {
      'main.ts': 'export class Foo { bar = 1 }',
      'tsconfig.json': JSON.stringify({
        compilerOptions: { target: 'ESNext', useDefineForClassFields: false },
      }),
    });
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const output = path.join(dir, 'dist', 'main.js');

    // The plugin finds the tsconfig with its own resolver, not with the `tsconfig` option.
    const watcher = watch({
      input: path.join(dir, 'main.ts'),
      cwd: dir,
      tsconfig: false,
      plugins: [viteTransformPlugin({ root: dir })],
      output: { file: output },
    });

    try {
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).toContain('this.bar = 1');

      await editFile(
        path.join(dir, 'tsconfig.json'),
        JSON.stringify({
          compilerOptions: { target: 'ESNext', useDefineForClassFields: true },
        }),
      );
      await expect.poll(() => fs.readFileSync(output, 'utf-8')).not.toContain('this.bar = 1');
      expect(fs.readFileSync(output, 'utf-8')).toContain('bar = 1');
    } finally {
      await watcher.close();
    }
  },
);

// https://github.com/rolldown/rolldown/issues/8937
test.concurrent(
  'watcher.close() should cancel an in-progress build',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-close-cancel-build', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const delayPlugin = {
      name: 'delay-plugin',
      async buildStart() {
        await sleep(2000);
      },
    };

    const watcher = watch({
      input,
      output: { file: output },
      plugins: [delayPlugin],
    });

    const events: string[] = [];
    watcher.on('event', (event) => {
      events.push(event.code);
    });

    const closeFn = vi.fn();
    watcher.on('close', closeFn);

    await sleep(500);
    await watcher.close();

    expect(closeFn).toHaveBeenCalled();

    expect(events).not.toContain('BUNDLE_END');
    expect(events).not.toContain('END');

    expect(fs.existsSync(output)).toBe(false);
  },
);

// The close of one event result runs `closeBundle` for that build only. The watcher keeps the
// options for the next rebuilds, so that close must not release their JS functions.
// See internal-docs/bundler-data-lifecycle/implementation.md ("JS callback lifetime").
test.concurrent(
  'a rebuild after an event result close still calls the option functions',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-result-close-option-functions',
      retryCount,
    );
    const entryFileNames = vi.fn(() => '[name].js');
    const watcher = watch({ input, output: { dir: outputDir, entryFileNames } });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const results: string[] = [];
    let onResult: (() => void) | undefined;
    watcher.on('event', async (event) => {
      if (event.code === 'BUNDLE_END') {
        await event.result.close();
        results.push('end');
        onResult?.();
      } else if (event.code === 'ERROR') {
        await event.result.close();
        results.push(`error: ${event.error.message}`);
        onResult?.();
      }
    });

    await new Promise<void>((resolve) => (onResult = resolve));
    expect(entryFileNames).toHaveBeenCalled();
    entryFileNames.mockClear();

    const rebuilt = new Promise<void>((resolve) => (onResult = resolve));
    await editFile(input, 'console.log(2)');
    await rebuilt;
    expect(results).toEqual(['end', 'end']);
    expect(entryFileNames).toHaveBeenCalled();
  },
);

// `watcher.close()` can run while an event result close still runs `closeBundle`. Then the watcher
// close does not wait for that hook. So it must not release the JS functions of the options
// before the hook ends.
// See internal-docs/bundler-data-lifecycle/implementation.md ("JS callback lifetime").
test.concurrent(
  'a pending event result close keeps the option functions until its closeBundle ends',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-pending-result-close-option-functions',
      retryCount,
    );
    let hookStarted!: () => void;
    const started = new Promise<void>((resolve) => (hookStarted = resolve));
    let releaseHook!: () => void;
    const paused = new Promise<void>((resolve) => (releaseHook = resolve));
    let resultClosed!: () => void;
    const closed = new Promise<void>((resolve) => (resultClosed = resolve));
    let resolved: unknown;

    const watcher = watch({
      input,
      output: { dir: outputDir },
      external: (id) => id === 'ext',
      plugins: [
        {
          name: 'paused-close-bundle',
          async closeBundle() {
            hookStarted();
            await paused;
            resolved = await this.resolve('ext').then(
              (result) => result?.external,
              (error: Error) => (error.cause as Error | undefined)?.message ?? error.message,
            );
          },
        },
      ],
    });
    onTestFinished(async () => {
      // A second close does nothing. This one stops the watcher if the test fails early.
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    watcher.on('event', async (event) => {
      if (event.code === 'BUNDLE_END' || event.code === 'ERROR') {
        await event.result.close();
        resultClosed();
      }
    });

    await started;
    await watcher.close();
    releaseHook();
    await closed;
    expect(resolved).toBe(true);
  },
);

// The event result keeps the plugin driver after the watcher closes, so a kept plugin context still
// reaches an option function, which the close released.
test.concurrent(
  'a kept plugin context gets a clear error when an option function runs after the watcher closes',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput('watch-kept-context', retryCount);
    let context: { resolve(id: string): Promise<unknown> } | undefined;
    const keepContext = (value: typeof context) => {
      context = value;
    };
    const watcher = watch({
      input,
      output: { dir: outputDir },
      external: (id) => id === 'ext',
      plugins: [
        {
          name: 'keep-context',
          buildStart() {
            keepContext(this);
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const result = await new Promise<{ close(): Promise<void> }>((resolve) => {
      watcher.on('event', async (event) => {
        if (event.code === 'BUNDLE_END' || event.code === 'ERROR') {
          await event.result.close();
          resolve(event.result);
        }
      });
    });
    await expect(context!.resolve('ext')).resolves.toMatchObject({ id: 'ext', external: true });
    await watcher.close();

    const error = await context!.resolve('ext').catch((error: unknown) => error);
    // This use keeps the event result alive during the `resolve` above.
    await result.close();
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe('Errored while resolving "ext" in `this.resolve`.');
    expect(((error as Error).cause as Error).message).toContain(
      'external option: A JS function of the bundler options was called after the bundle closed.',
    );
  },
);

// https://github.com/rolldown/rolldown/issues/11223
test.concurrent(
  'a later build does not keep the `moduleSideEffects: false` of an earlier build',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, output, dir } = createTestInputAndOutput('watch-reset-side-effects', retryCount);
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const source = path.join(dir, 'mod-source.js');
    fs.writeFileSync(input, `import 'virtual:mod'`);
    fs.writeFileSync(source, 'export const value = 1');

    const watcher = watch({
      input,
      output: { file: output },
      plugins: [
        {
          name: 'toggle-side-effects',
          resolveId: (id) => (id === 'virtual:mod' ? '\0virtual:mod' : undefined),
          load(id) {
            if (id !== '\0virtual:mod') return;
            this.addWatchFile(source);
            return fs.readFileSync(source, 'utf8');
          },
          transform(code, id) {
            if (id !== '\0virtual:mod') return;
            // No opinion once the module has a top-level effect.
            return code.includes('EFFECT') ? { code } : { code, moduleSideEffects: false };
          },
        },
      ],
    });

    try {
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).not.toContain('EFFECT');

      await editFile(source, 'globalThis.EFFECT = true\nexport const value = 1');
      await waitBuildFinished(watcher);
      expect(fs.readFileSync(output, 'utf-8')).toContain('EFFECT');
    } finally {
      await watcher.close();
    }
  },
);

test.concurrent(
  'watch emits ERROR and END when setup fails in options hook',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-options-hook-error',
      retryCount,
    );
    const watcher = watch({
      input,
      output: { dir: outputDir },
      plugins: [
        {
          name: 'fail-options',
          options() {
            throw new Error('options setup failed');
          },
        },
      ],
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    let errorMessage: string | undefined;
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          errorMessage = event.error.message;
          await event.result.close();
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'ERROR', 'END']);
    expect(errorMessage).toBe('options setup failed');
  },
);

test.concurrent(
  'watch does not emit setup ERROR after immediate watcher.close()',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-close-before-setup-error',
      retryCount,
    );
    onTestFinished(() => {
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const watcher = watch({
      input,
      output: {
        dir: outputDir,
        codeSplitting: false,
        manualChunks: () => 'vendor',
      },
    });
    const events: string[] = [];
    const closeFn = vi.fn();
    watcher.on('event', (event) => {
      events.push(event.code);
    });
    watcher.on('close', closeFn);

    await watcher.close();
    await sleep(50);

    expect(closeFn).toHaveBeenCalledTimes(1);
    expect(events).toEqual([]);
  },
);

test.concurrent.for([
  ['configs', 'bad-first'],
  ['configs', 'good-first'],
  ['outputs', 'bad-first'],
  ['outputs', 'good-first'],
] as const)(
  'watch isolates setup failure to its task (%s, %s)',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ([shape, order], { task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, dir } = createTestInputAndOutput(
      `watch-sibling-setup-error-${shape}-${order}`,
      retryCount,
      'export const answer = 42;\n',
    );
    const badFile = path.join(dir, 'bad.js');
    const validFile = path.join(dir, 'valid.js');
    const badOutput: OutputOptions = {
      format: 'es',
      file: badFile,
      codeSplitting: false,
      manualChunks: () => 'vendor',
    };
    const goodOutput: OutputOptions = {
      format: 'es',
      file: validFile,
    };
    const outputs = order === 'bad-first' ? [badOutput, goodOutput] : [goodOutput, badOutput];
    const config =
      shape === 'configs'
        ? outputs.map((output) => ({ input, output }))
        : { input, output: outputs };

    const watcher = watch(config);
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    const errors: string[] = [];
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          errors.push(event.error.message);
          await event.result.close();
        } else if (event.code === 'BUNDLE_END') {
          await event.result.close();
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(
      order === 'bad-first'
        ? ['START', 'ERROR', 'BUNDLE_START', 'BUNDLE_END', 'END']
        : ['START', 'BUNDLE_START', 'BUNDLE_END', 'ERROR', 'END'],
    );
    expect(errors).toEqual([
      'Invalid configuration: "output.manualChunks" cannot be used when "output.codeSplitting" is set to false.',
    ]);
    expect(fs.existsSync(badFile)).toBe(false);
    expect(fs.readFileSync(validFile, 'utf-8')).toContain('answer = 42');
  },
);

test.concurrent(
  'watch continues to END when an async setup ERROR listener rejects',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-setup-error-listener-reject',
      retryCount,
    );
    const watcher = watch({
      input,
      output: {
        dir: outputDir,
        codeSplitting: false,
        manualChunks: () => 'vendor',
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          await event.result.close();
          throw new Error('listener failed');
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'ERROR', 'END']);
  },
);

test.concurrent(
  'watch delivers remaining setup ERROR events and valid siblings after a listener rejects',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, dir } = createTestInputAndOutput(
      'watch-setup-error-listener-reject-mixed',
      retryCount,
      'export const answer = 42;\n',
    );
    const validFile = path.join(dir, 'valid.js');
    const watcher = watch([
      {
        input,
        output: { format: 'es', file: path.join(dir, 'bad-1.js') },
        plugins: [
          {
            name: 'fail-1',
            options() {
              throw new Error('first setup failure');
            },
          },
        ],
      },
      {
        input,
        output: { format: 'es', file: path.join(dir, 'bad-2.js') },
        plugins: [
          {
            name: 'fail-2',
            options() {
              throw new Error('second setup failure');
            },
          },
        ],
      },
      {
        input,
        output: { format: 'es', file: validFile },
      },
    ]);
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    const errors: string[] = [];
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          errors.push(event.error.message);
          await event.result.close();
          if (errors.length === 1) {
            throw new Error('listener failed');
          }
        } else if (event.code === 'BUNDLE_END') {
          await event.result.close();
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'ERROR', 'ERROR', 'BUNDLE_START', 'BUNDLE_END', 'END']);
    expect(errors).toEqual(['first setup failure', 'second setup failure']);
    expect(fs.readFileSync(validFile, 'utf-8')).toContain('answer = 42');
  },
);

test.concurrent(
  'watch isolates unprintable thrown setup values to their task',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, dir } = createTestInputAndOutput(
      'watch-setup-error-unprintable',
      retryCount,
      'export const answer = 42;\n',
    );
    const validFile = path.join(dir, 'valid.js');
    const throwingTag = Object.defineProperty(Object.create(null), Symbol.toStringTag, {
      get() {
        throw new Error('toStringTag failed');
      },
    });
    const watcher = watch([
      {
        input,
        output: { format: 'es', file: path.join(dir, 'bad-1.js') },
        plugins: [
          {
            name: 'throw-null-proto',
            options() {
              throw Object.create(null);
            },
          },
        ],
      },
      {
        input,
        output: { format: 'es', file: path.join(dir, 'bad-2.js') },
        plugins: [
          {
            name: 'throw-to-string-tag',
            options() {
              throw throwingTag;
            },
          },
        ],
      },
      {
        input,
        output: { format: 'es', file: validFile },
      },
    ]);
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    const errors: string[] = [];
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          errors.push(event.error.message);
          await event.result.close();
        } else if (event.code === 'BUNDLE_END') {
          await event.result.close();
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'ERROR', 'ERROR', 'BUNDLE_START', 'BUNDLE_END', 'END']);
    expect(errors).toEqual(['[object Object]', '[unprintable object]']);
    expect(fs.readFileSync(validFile, 'utf-8')).toContain('answer = 42');
  },
);

test.concurrent(
  'watch emits ERROR and END for object-form output.manualChunks',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-object-manual-chunks',
      retryCount,
    );
    const watcher = watch({
      input,
      output: {
        dir: outputDir,
        // @ts-expect-error object form is not supported
        manualChunks: { vendor: [input] },
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    let errorMessage: string | undefined;
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'ERROR') {
          errorMessage = event.error.message;
          await event.result.close();
        } else if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'ERROR', 'END']);
    expect(errorMessage).toBe(
      'Invalid value for "output.manualChunks": the object form is not supported. Use "output.codeSplitting.groups" instead. See https://rolldown.rs/in-depth/manual-code-splitting',
    );
  },
);

test.concurrent(
  'watch preserves codeSplitting precedence when object-form manualChunks is also set',
  { retry: TEST_RETRY, timeout: TEST_TIMEOUT },
  async ({ task, expect, onTestFinished }) => {
    const retryCount = task.result?.retryCount ?? 0;
    const { input, outputDir, dir } = createTestInputAndOutput(
      'watch-code-splitting-overrides-manual-chunks',
      retryCount,
    );
    const watcher = watch({
      input,
      output: {
        dir: outputDir,
        codeSplitting: { groups: [] },
        // @ts-expect-error object form is not supported
        manualChunks: { vendor: [input] },
      },
    });
    onTestFinished(async () => {
      await watcher.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    const events: string[] = [];
    const ended = new Promise<void>((resolve) => {
      watcher.on('event', async (event) => {
        events.push(event.code);
        if (event.code === 'BUNDLE_END' || event.code === 'ERROR') {
          await event.result.close();
        }
        if (event.code === 'END') {
          resolve();
        }
      });
    });

    await ended;
    expect(events).toEqual(['START', 'BUNDLE_START', 'BUNDLE_END', 'END']);
  },
);
