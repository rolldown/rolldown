// Runs `packages/workerd/dist` in workerd (Miniflare). Build it first with `just build-rolldown` and
// `pnpm --filter rolldown build-workerd-pkg:release`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';

import { Miniflare } from 'miniflare';

import { buildOptions, entry, files, here, nativeOutput, wasm } from './fixtures.mjs';

function startWorker(t, { eager = true, flags = [], date = '2026-06-01' } = {}) {
  const local = (file) => ({ type: 'esm', contents: readFileSync(path.join(here, file), 'utf8') });
  const mf = new Miniflare({
    workers: [
      {
        config: {
          name: 'rolldown',
          compatibilityDate: date,
          compatibilityFlags: flags,
          manifest: {
            mainModule: 'worker.js',
            modules: {
              'worker.js': local('worker.js'),
              'virtual-files.js': local('virtual-files.js'),
              'config.js': {
                type: 'esm',
                contents: `export default ${JSON.stringify({ eager })};`,
              },
              'files.js': { type: 'esm', contents: `export default ${JSON.stringify(files)};` },
              // The package's import names, as a Worker that depends on it uses them.
              '@rolldown/workerd': { type: 'esm', contents: readFileSync(entry, 'utf8') },
              '@rolldown/workerd/rolldown.wasm': {
                type: 'wasm',
                contents: new Uint8Array(readFileSync(wasm)),
              },
            },
          },
        },
      },
    ],
  });
  t.after(() => mf.dispose());
  return async (op, options) => {
    const response = await mf.dispatchFetch('http://localhost/', {
      method: 'POST',
      body: JSON.stringify({ op, options }),
    });
    return response.json();
  };
}

function ok(response) {
  assert.equal(response.ok, true, response.error);
  return response.result;
}

test('module-scope instance without compatibility flags: output equals native and stays readable after dispose', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('build-then-dispose', buildOptions)).output, nativeOutput);
});

test('instance made in a request, with nodejs_compat: output equals native', async (t) => {
  const call = startWorker(t, { eager: false, flags: ['nodejs_compat'] });
  assert.deepEqual(ok(await call('build', buildOptions)).output, nativeOutput);
});

test('createInstance() fails without the global MessageChannel', async (t) => {
  const call = startWorker(t, { eager: false, date: '2025-08-14' });
  assert.match((await call('build', buildOptions)).error, /expose_global_message_channel/);
});

// Each request has its own I/O context in workerd. The shared instance must
// finish a build whose hooks wait on timers of its own request after another
// request has ended.
test('builds of overlapping requests on one instance, with hooks that wait on timers', async (t) => {
  const call = startWorker(t);
  let slowDone = false;
  const slow = call('build-waiting', { ...buildOptions, waitMs: 300 }).finally(() => {
    slowDone = true;
  });
  await new Promise((resolve) => setTimeout(resolve, 50));
  const fast = ok(await call('build-waiting', { ...buildOptions, waitMs: 1 }));
  assert.equal(slowDone, false, 'the two builds did not overlap');
  assert.deepEqual(fast.output, nativeOutput);
  assert.deepEqual(ok(await slow).output, nativeOutput);
});

// The devtools writer runs on the loop, as `spawn_blocking` has no threads here.
test('devtools: output equals native', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('build', { ...buildOptions, devtools: {} })).output, nativeOutput);
});

test('transform() and minify()', async (t) => {
  const call = startWorker(t);
  const transformed = ok(await call('transform', { jsx: { runtime: 'automatic' } }));
  assert.match(transformed.code, /react\/jsx-runtime/);
  assert.doesNotMatch(transformed.code, /: string/);
  const minified = ok(await call('minify', { compress: true, mangle: true }));
  assert.ok(minified.code.length < files['/src/util.js'].length);
});

// There is no native MagicString here, so a plugin that checks `meta.magicString` falls back.
test('this.parse() and meta.magicString in a plugin', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('plugin-helpers')), {
    type: 'Program',
    transformMagicString: 'undefined',
    renderChunkMagicString: 'undefined',
  });
});

// Without `nodejs_compat` there is no `Buffer`.
test('a binary asset without compatibility flags', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('binary-asset')).bytes, [1, 2, 3]);
});

test('dispose() fails a build that never ends', async (t) => {
  const call = startWorker(t);
  const disposed = ok(await call('dispose-stuck-build'));
  assert.match(disposed.stuck, /disposal has started/);
  assert.equal(disposed.disposed, true);
});

test('dispose() stops the wasm work of a running build', async (t) => {
  const call = startWorker(t);
  const result = ok(await call('dispose-mid-build'));
  assert.match(result.failed, /disposal has started/);
  assert.equal(result.loadsAfter, result.loadsAtDispose);
});

test('a build on another instance rejects while one is active', async (t) => {
  const call = startWorker(t);
  const result = ok(await call('two-instances', buildOptions));
  assert.match(result.blocked, /currently active/);
  assert.deepEqual(result.output, nativeOutput);
});

test(
  'builds that outlive their instance do not touch the next one',
  { timeout: 10_000 },
  async (t) => {
    const call = startWorker(t);
    const result = ok(await call('outlive-instance'));
    assert.match(result.stale, /disposal has started/);
    for (const late of result.late) assert.match(late, /disposal has started/);
    assert.equal(result.staleRan, false);
    assert.equal(result.nextBuilt, true);
  },
);

test('a memory cap breaks the instance cleanly, and a new instance works', async (t) => {
  const call = startWorker(t);
  assert.match((await call('reset', { maximumMemoryPages: 1 })).error, /below the \d+ pages/);
  ok(await call('reset', { maximumMemoryPages: 160 }));
  const failed = await call('build', { input: '/big.js', cwd: '/' });
  assert.equal(failed.ok, false);
  assert.match(failed.error, /ran out of memory.*maximum 10 MiB/);
  assert.equal(failed.broken, true);
  const again = await call('build', buildOptions);
  assert.equal(again.ok, false);
  assert.equal(again.error, failed.error);
  ok(await call('dispose'));

  ok(await call('reset'));
  assert.deepEqual(ok(await call('build', buildOptions)).output, nativeOutput);
});
