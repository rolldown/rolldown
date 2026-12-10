// End-to-end suite for `@rolldown/workerd` inside real workerd (Miniflare):
// output equal to native Rolldown, with and without `nodejs_compat`, an
// instance made at module scope or in a request, overlapping builds,
// `transform()` / `minify()`, and recovery from a memory cap.
//
// Runs against `packages/workerd/dist`; build it first with
// `pnpm --filter rolldown build-workerd-pkg:release`.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { Miniflare } from 'miniflare';
import { build as nativeBuild } from 'rolldown';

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
  const virtualFiles = {
    name: 'virtual-files',
    resolveId(source, importer) {
      if (source in files) return source;
      if (importer && source.startsWith('.')) {
        const id = new URL(source, `file://${importer}`).pathname;
        for (const candidate of [id, `${id}.ts`, `${id}.tsx`, `${id}.js`]) {
          if (candidate in files) return candidate;
        }
      }
      return { id: source, external: true };
    },
    load: (id) => files[id] ?? null,
  };
  const { output } = await nativeBuild({ ...options, plugins: [virtualFiles], write: false });
  return output.map((item) =>
    item.type === 'chunk'
      ? { fileName: item.fileName, code: item.code, map: item.map && JSON.stringify(item.map) }
      : { fileName: item.fileName, source: String(item.source) },
  );
}

function startWorker({ eager, flags = [] }) {
  const source = readFileSync(path.join(here, 'worker.js'), 'utf8')
    .replaceAll("'@rolldown/workerd/rolldown.wasm'", "'./rolldown-binding.wasm32-emscripten.wasm'")
    .replaceAll("'@rolldown/workerd'", "'./workerd.mjs'")
    .replace('const EAGER = __EAGER__;', `const EAGER = ${eager};`);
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
              'worker.js': { type: 'esm', contents: source },
              'files.js': { type: 'esm', contents: `export default ${JSON.stringify(files)};` },
              'workerd.mjs': { type: 'esm', contents: readFileSync(entry, 'utf8') },
              'rolldown-binding.wasm32-emscripten.wasm': {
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

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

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

let failures = 0;
for (const { name, fn } of tests) {
  const start = performance.now();
  try {
    await fn();
    console.log(`ok   ${name} (${Math.round(performance.now() - start)} ms)`);
  } catch (error) {
    failures += 1;
    console.log(`FAIL ${name}\n${error?.stack ?? error}`);
  }
}
console.log(`${tests.length - failures} passed, ${failures} failed`);
process.exitCode = failures === 0 ? 0 : 1;
