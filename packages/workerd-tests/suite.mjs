// Runs `packages/workerd/dist` in workerd (Miniflare). Build it first with `just build-rolldown` and
// `pnpm --filter rolldown build-workerd-pkg:release`.
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';

import { Miniflare } from 'miniflare';

import { buildOptions, bundleWorker, distDir, files, nativeOutput, wasm } from './fixtures.mjs';

const workerCode = await bundleWorker('worker.js');

function startWorker(t, { flags = [], date = '2026-06-01', code = workerCode } = {}) {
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
              'worker.js': { type: 'esm', contents: code },
              'files.js': { type: 'esm', contents: `export default ${JSON.stringify(files)};` },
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

test('the default instance without compatibility flags: rolldown() output equals native', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('rolldown', buildOptions)).output, nativeOutput);
});

test('an instance made in a request, with nodejs_compat: withInstance() output equals native', async (t) => {
  const call = startWorker(t, { flags: ['nodejs_compat'] });
  assert.deepEqual(ok(await call('build-on-instance', buildOptions)).output, nativeOutput);
});

test('without the global MessageChannel the Worker starts, and calls fail', async (t) => {
  const call = startWorker(t, { date: '2025-08-14' });
  assert.match((await call('build', buildOptions)).error, /expose_global_message_channel/);
  assert.match(
    (await call('build-on-instance', buildOptions)).error,
    /expose_global_message_channel/,
  );
});

// Each request has its own I/O context in workerd. The default instance must
// finish a build whose hooks wait on timers of its own request after another
// request has ended.
test('builds of overlapping requests, with hooks that wait on timers', async (t) => {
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

test('rolldown/utils and rolldown/parseAst', async (t) => {
  const call = startWorker(t);
  const result = ok(
    await call('utils', {
      transform: { jsx: { runtime: 'automatic' } },
      minify: { compress: true, mangle: true },
    }),
  );
  assert.match(result.transformed, /react\/jsx-runtime/);
  assert.doesNotMatch(result.transformed, /: string/);
  assert.ok(result.minified.length < files['/src/util.js'].length);
  assert.equal(result.astType, 'Program');
  assert.equal(result.isTsconfigCache, true);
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

test('watch(), file output and RolldownMagicString throw, and memfs is undefined', async (t) => {
  const call = startWorker(t);
  const result = ok(await call('unsupported', buildOptions));
  assert.match(result.watch, /no watch mode/);
  assert.match(result.write, /cannot write files/);
  assert.match(result.magicString, /no native MagicString/);
  assert.equal(result.memfs, 'undefined');
});

test('replacePlugin() at module scope, with only /plugins imported', async (t) => {
  const call = startWorker(t, { code: await bundleWorker('module-scope-worker.js') });
  assert.equal(ok(await call()), 'builtin:replace');
});

// Bundlers resolve these URLs at build time.
test('every `new URL()` relative to a module names a file of the package', () => {
  for (const file of readdirSync(distDir, { recursive: true })) {
    if (!file.endsWith('.mjs')) continue;
    const code = readFileSync(path.join(distDir, file), 'utf8');
    for (const [, , url] of code.matchAll(/new URL\((["'])([^"']+)\1,\s*import\.meta\.url\)/g)) {
      assert.ok(existsSync(path.join(distDir, path.dirname(file), url)), `${file}: ${url}`);
    }
  }
});

// Without `nodejs_compat` there is no `Buffer`.
test('a binary asset without compatibility flags', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('binary-asset')).bytes, [1, 2, 3]);
});

test('a new default instance replaces one that has ended', { timeout: 10_000 }, async (t) => {
  const call = startWorker(t);
  const result = ok(await call('replace-default', buildOptions));
  assert.match(result.stuck, /disposal has started/);
  assert.match(result.during, /a new one is being created/);
  assert.equal(result.firstDisposed, true);
  assert.equal(result.replaced, true);
  assert.deepEqual(result.output, nativeOutput);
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

test('a call on another instance rejects while one is active', async (t) => {
  const call = startWorker(t);
  const result = ok(await call('two-instances', buildOptions));
  assert.match(result.blocked, /currently active/);
  assert.deepEqual(result.output, nativeOutput);
});

test('a build on the default instance ends while another instance is active', async (t) => {
  const call = startWorker(t);
  assert.deepEqual(ok(await call('end-while-other-active', buildOptions)).output, nativeOutput);
});

test(
  'builds that outlive their instance do not stop the async runtime of the default instance',
  { timeout: 10_000 },
  async (t) => {
    const call = startWorker(t);
    const result = ok(await call('outlive-instance', buildOptions));
    for (const stale of result.stale) assert.match(stale, /disposal has started/);
    assert.deepEqual(result.output, nativeOutput);
  },
);

test('a memory cap breaks the instance cleanly, and a new instance works', async (t) => {
  const call = startWorker(t);
  assert.match((await call('reset', { maximumMemoryPages: 1 })).error, /below the \d+ pages/);
  ok(await call('reset', { maximumMemoryPages: 160 }));
  const failed = await call('build-on-instance', { input: '/big.js', cwd: '/' });
  assert.equal(failed.ok, false);
  assert.match(failed.error, /ran out of memory.*maximum 10 MiB/);
  assert.equal(failed.broken, true);
  const again = await call('build-on-instance', buildOptions);
  assert.equal(again.ok, false);
  assert.equal(again.error, failed.error);
  ok(await call('dispose'));

  ok(await call('reset'));
  assert.deepEqual(ok(await call('build-on-instance', buildOptions)).output, nativeOutput);
});
