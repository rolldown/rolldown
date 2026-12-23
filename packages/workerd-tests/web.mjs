// Smoke test for `@rolldown/workerd` in Chrome: in a web page and in a Web Worker, both without
// cross-origin isolation, so with no shared memory. Output equal to native Rolldown.
//
// Runs against `packages/workerd/dist`, like suite.mjs, with the files of its default condition.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { createServer } from 'node:http';
import path from 'node:path';
import { after, before, test } from 'node:test';

import { chromium } from 'playwright';

import { buildOptions, distDir, files, here, nativeOutput } from './fixtures.mjs';

const routes = {
  '/': ['text/html', '<!doctype html><title>@rolldown/workerd</title>'],
  '/virtual-files.js': ['text/javascript', readFileSync(path.join(here, 'virtual-files.js'))],
  '/web-build.js': ['text/javascript', readFileSync(path.join(here, 'web-build.js'))],
};
for (const file of readdirSync(distDir, { recursive: true })) {
  const type = file.endsWith('.mjs')
    ? 'text/javascript'
    : file.endsWith('.wasm')
      ? 'application/wasm'
      : undefined;
  if (type)
    routes[`/dist/${file.split(path.sep).join('/')}`] = [
      type,
      readFileSync(path.join(distDir, file)),
    ];
}

let server;
let browser;
let page;

before(async () => {
  server = createServer((req, res) => {
    const route = routes[req.url];
    if (!route) return res.writeHead(404).end();
    res.writeHead(200, { 'content-type': route[0] }).end(route[1]);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  browser = await chromium.launch({
    headless: true,
    // CI uses the runner's system Chrome, like packages/browser-tests.
    channel: process.env.CI ? 'chrome' : undefined,
  });
  page = await browser.newPage();
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
});

after(async () => {
  await browser?.close();
  server?.close();
});

function assertResult({ crossOriginIsolated, type, output, instanceOutput }) {
  assert.equal(crossOriginIsolated, false);
  assert.equal(type, 'Program');
  assert.deepEqual(output, nativeOutput);
  assert.deepEqual(instanceOutput, nativeOutput);
}

test('a web page: output equals native', async () => {
  const result = await page.evaluate(
    async ([files, options]) => {
      const { run } = await import('./web-build.js');
      return run(files, options);
    },
    [files, buildOptions],
  );
  assertResult(result);
});

test('a failed download rejects the calls, and getDefaultInstance() tries again', async (t) => {
  const page = await browser.newPage();
  t.after(() => page.close());
  await page.route('**/*.wasm', (route) => route.fulfill({ status: 503 }), { times: 1 });
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  const result = await page.evaluate(async () => {
    const { getDefaultInstance } = await import('./dist/index.mjs');
    const { parseAst } = await import('./dist/parse-ast-index.mjs');
    let error;
    try {
      parseAst('0');
    } catch (e) {
      error = e.message;
    }
    await getDefaultInstance();
    return { error, type: parseAst('0').type };
  });
  assert.match(result.error, /^Failed to load .*\.wasm: 503$/);
  assert.equal(result.type, 'Program');
});

test('a Web Worker: output equals native', async () => {
  const result = await page.evaluate(
    ([files, options]) =>
      new Promise((resolve, reject) => {
        const worker = new Worker('./web-build.js', { type: 'module' });
        worker.onmessage = ({ data }) => {
          if (data === 'ready') return worker.postMessage({ files, options });
          worker.terminate();
          resolve(data);
        };
        worker.onerror = (event) => reject(new Error(event.message));
      }),
    [files, buildOptions],
  );
  assert.equal(result.error, undefined, result.error);
  assertResult(result);
});
