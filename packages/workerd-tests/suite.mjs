// End-to-end suite for `@rolldown/workerd` inside real workerd (Miniflare):
// output equal to native Rolldown, with and without `nodejs_compat`, an
// instance made at module scope or in a request, a result read after its
// instance is disposed, overlapping builds, `transform()` / `minify()`,
// plugin `this.parse()` and binary assets, a build that outlives its
// instance, and recovery from a memory cap.
//
// Runs against `packages/workerd/dist`; build it first with
// `pnpm --filter rolldown build-workerd-pkg:release`.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { Miniflare } from 'miniflare';
import { build as nativeBuild } from 'rolldown';

import { plainOutput, virtualFiles } from './virtual-files.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.resolve(here, '../workerd/dist');
const entry = path.join(distDir, 'workerd.mjs');
const wasm = path.join(distDir, 'rolldown-binding.wasm32-emscripten.wasm');
for (const file of [entry, wasm]) {
  if (!existsSync(file)) {
    throw new Error(
      `Missing ${path.relative(process.cwd(), file)}; build it with ` +
        '`pnpm --filter rolldown build-workerd-pkg:release`',
    );
  }
}

const files = {
  '/src/main.ts': [
    "import { App } from './app';",
    "import { sum, unused } from './util';",
    'interface Options { size: number }',
    'export const options: Options = { size: sum(1, 2) };',
    'export { App };',
    "export const lazy = () => import('./lazy');",
  ].join('\n'),
  '/src/app.tsx': [
    "import { useState } from 'react';",
    'export function App({ name }: { name: string }) {',
    '  const [count] = useState(0);',
    '  return <div title={name}>{count}</div>;',
    '}',
  ].join('\n'),
  '/src/util.js': [
    'export function sum(a, b) {',
    '  const total = a + b;',
    '  return total;',
    '}',
    'export function unused() {',
    "  return 'dropped';",
    '}',
  ].join('\n'),
  '/src/lazy.ts': "export default 'lazy' as string;",
  // Enough code that building it needs well over 10 MiB of Wasm memory.
  '/big.js': Array.from(
    { length: 20000 },
    (_, i) => `export function f${i}(a) { return [a, ${i}, 'x${i}'].map((v) => v + ${i}); }`,
  ).join('\n'),
};

const buildOptions = {
  input: '/src/main.ts',
  cwd: '/',
  output: { format: 'esm', minify: true, sourcemap: true },
};

// The same build with native Rolldown, in this process.
async function nativeOutput(options) {
  const { output } = await nativeBuild({
    ...options,
    plugins: [virtualFiles(files)],
    write: false,
  });
  return plainOutput(output);
}

function startWorker({ eager, flags = [] }) {
  const local = (file) => ({ type: 'esm', contents: readFileSync(path.join(here, file), 'utf8') });
  const mf = new Miniflare({
    workers: [
      {
        config: {
          name: 'rolldown',
          compatibilityDate: '2026-06-01',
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
  const call = async (op, options) => {
    const response = await mf.dispatchFetch('http://localhost/', {
      method: 'POST',
      body: JSON.stringify({ op, options }),
    });
    return response.json();
  };
  return { call, dispose: () => mf.dispose() };
}

test('module-scope instance without compatibility flags: output equals native', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('build', buildOptions);
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.output, await nativeOutput(buildOptions));
  } finally {
    await worker.dispose();
  }
});

test('a result stays readable after its instance is disposed', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('build-then-dispose', buildOptions);
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.output, await nativeOutput(buildOptions));
  } finally {
    await worker.dispose();
  }
});

test('instance made in a request, with nodejs_compat: output equals native', async () => {
  const worker = startWorker({ eager: false, flags: ['nodejs_compat'] });
  try {
    const result = await worker.call('build', buildOptions);
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.output, await nativeOutput(buildOptions));
  } finally {
    await worker.dispose();
  }
});

test('overlapping builds on one instance', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('concurrent', buildOptions);
    assert.equal(result.ok, true, result.error);
    const expected = await nativeOutput(buildOptions);
    for (const output of result.result.outputs) assert.deepEqual(output, expected);
  } finally {
    await worker.dispose();
  }
});

test('transform() and minify()', async () => {
  const worker = startWorker({ eager: true });
  try {
    const transformed = await worker.call('transform', { jsx: { runtime: 'automatic' } });
    assert.equal(transformed.ok, true, transformed.error);
    assert.match(transformed.result.code, /react\/jsx-runtime/);
    assert.doesNotMatch(transformed.result.code, /: string/);
    const minified = await worker.call('minify', { compress: true, mangle: true });
    assert.equal(minified.ok, true, minified.error);
    assert.ok(minified.result.code.length < files['/src/util.js'].length);
  } finally {
    await worker.dispose();
  }
});

test('this.parse() in a plugin', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('parse');
    assert.equal(result.ok, true, result.error);
    assert.equal(result.result.type, 'Program');
  } finally {
    await worker.dispose();
  }
});

// Without `nodejs_compat` there is no `Buffer`.
test('a binary asset without compatibility flags', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('binary-asset');
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.bytes, [1, 2, 3]);
  } finally {
    await worker.dispose();
  }
});

test('dispose() fails a build that never ends, and a new instance works', async () => {
  const worker = startWorker({ eager: true });
  try {
    const disposed = await worker.call('dispose-stuck-build');
    assert.equal(disposed.ok, true, disposed.error);
    assert.match(disposed.result.stuck, /disposal has started/);
    assert.equal(disposed.result.disposed, true);

    const fresh = await worker.call('reset');
    assert.equal(fresh.ok, true, fresh.error);
    const result = await worker.call('build', buildOptions);
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.output, await nativeOutput(buildOptions));
  } finally {
    await worker.dispose();
  }
});

test('a build disposed in its options hook does not run on the next instance', async () => {
  const worker = startWorker({ eager: true });
  try {
    const result = await worker.call('dispose-in-options-hook');
    assert.equal(result.ok, true, result.error);
    assert.match(result.result.stale, /disposal has started/);
    assert.equal(result.result.staleRan, false);
    assert.equal(result.result.nextBuilt, true);
  } finally {
    await worker.dispose();
  }
});

test('a memory cap breaks the instance cleanly, and a new instance works', async () => {
  const worker = startWorker({ eager: true });
  try {
    const capped = await worker.call('reset', { maximumMemoryPages: 160 });
    assert.equal(capped.ok, true, capped.error);
    const failed = await worker.call('build', { input: '/big.js', cwd: '/' });
    assert.equal(failed.ok, false);
    assert.match(failed.error, /ran out of memory .*maximum 10 MiB/);
    assert.equal(failed.broken, true);
    // Every later call on the broken instance rejects with the same error.
    const again = await worker.call('build', buildOptions);
    assert.equal(again.ok, false);
    assert.equal(again.error, failed.error);
    const disposed = await worker.call('dispose');
    assert.equal(disposed.ok, true, disposed.error);

    const fresh = await worker.call('reset');
    assert.equal(fresh.ok, true, fresh.error);
    const result = await worker.call('build', buildOptions);
    assert.equal(result.ok, true, result.error);
    assert.deepEqual(result.result.output, await nativeOutput(buildOptions));
  } finally {
    await worker.dispose();
  }
});
