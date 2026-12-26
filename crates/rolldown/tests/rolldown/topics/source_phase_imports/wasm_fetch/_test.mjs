import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const distDir = path.join(fileURLToPath(new URL('.', import.meta.url)), 'dist');
const distPrefix = new URL('./dist/', import.meta.url).href;

let responseConfig = { status: 200, contentType: 'application/wasm', body: null, abort: false };

const server = http.createServer((req, res) => {
  const relPath = decodeURIComponent((req.url ?? '/').replace(/^\//, ''));
  const filePath = path.join(distDir, relPath);
  const body = responseConfig.body ?? fs.readFileSync(filePath);
  const headers = responseConfig.contentType ? { 'Content-Type': responseConfig.contentType } : {};
  res.writeHead(responseConfig.status, headers);
  if (responseConfig.abort) {
    res.write(body.subarray(0, 8));
    setTimeout(() => res.destroy(), 10);
    return;
  }
  res.end(body);
});

await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();

const originalFetch = globalThis.fetch;
const originalCompileStreaming = WebAssembly.compileStreaming;
const originalCompile = WebAssembly.compile;

let streamingCalls = 0;
let compileCalls = 0;

globalThis.fetch = (input, init) => {
  const url = typeof input === 'string' ? input : String(input);
  if (url.startsWith(distPrefix)) {
    return originalFetch(`http://127.0.0.1:${port}/${url.slice(distPrefix.length)}`, init);
  }
  return originalFetch(input, init);
};

WebAssembly.compileStreaming = (...args) => {
  streamingCalls++;
  return originalCompileStreaming.apply(WebAssembly, args);
};

WebAssembly.compile = (...args) => {
  compileCalls++;
  return originalCompile.apply(WebAssembly, args);
};

async function runCase(name, config, { disableStreaming = false } = {}) {
  responseConfig = {
    status: 200,
    contentType: 'application/wasm',
    body: null,
    abort: false,
    ...config,
  };
  streamingCalls = 0;
  compileCalls = 0;
  const saved = WebAssembly.compileStreaming;
  if (disableStreaming) WebAssembly.compileStreaming = undefined;
  try {
    return await import(`./dist/main.js?case=${name}`);
  } finally {
    WebAssembly.compileStreaming = saved;
  }
}

try {
  // Control: application/wasm uses streaming compilation.
  const streaming = await runCase('application-wasm', { contentType: 'application/wasm' });
  assert.ok(streaming.wasm instanceof WebAssembly.Module);
  assert.equal(new WebAssembly.Instance(streaming.wasm).exports.add(1, 2), 3);
  assert.equal(streamingCalls, 1);
  assert.equal(compileCalls, 0);

  // Mixed-case and uppercase Wasm MIME types try compileStreaming (for browsers that stream per
  // spec) and fall back cleanly when the runtime rejects with TypeError before reading the body.
  for (const [name, contentType] of [
    ['mixed-case-wasm', 'Application/Wasm'],
    ['uppercase-wasm', 'APPLICATION/WASM'],
  ]) {
    const mod = await runCase(name, { contentType });
    assert.ok(mod.wasm instanceof WebAssembly.Module);
    assert.equal(new WebAssembly.Instance(mod.wasm).exports.add(1, 2), 3);
    assert.equal(streamingCalls, 1);
  }

  // Target: application/octet-stream falls back to arrayBuffer() + WebAssembly.compile().
  const octetStream = await runCase('octet-stream', { contentType: 'application/octet-stream' });
  assert.ok(octetStream.wasm instanceof WebAssembly.Module);
  assert.equal(new WebAssembly.Instance(octetStream.wasm).exports.add(1, 2), 3);
  assert.equal(streamingCalls, 0);
  assert.equal(compileCalls, 1);

  // MIME type with parameters is rejected by compileStreaming per spec, so it falls back.
  const withParams = await runCase('mime-params', {
    contentType: 'application/wasm; charset=utf-8',
  });
  assert.ok(withParams.wasm instanceof WebAssembly.Module);
  assert.equal(new WebAssembly.Instance(withParams.wasm).exports.add(1, 2), 3);
  assert.equal(streamingCalls, 0);
  assert.equal(compileCalls, 1);

  // Missing Content-Type falls back.
  const noMime = await runCase('no-mime', { contentType: null });
  assert.ok(noMime.wasm instanceof WebAssembly.Module);
  assert.equal(new WebAssembly.Instance(noMime.wasm).exports.add(1, 2), 3);
  assert.equal(streamingCalls, 0);
  assert.equal(compileCalls, 1);

  // Missing WebAssembly.compileStreaming falls back even with application/wasm.
  const noStreaming = await runCase(
    'no-compile-streaming',
    { contentType: 'application/wasm' },
    { disableStreaming: true },
  );
  assert.ok(noStreaming.wasm instanceof WebAssembly.Module);
  assert.equal(new WebAssembly.Instance(noStreaming.wasm).exports.add(1, 2), 3);
  assert.equal(streamingCalls, 0);
  assert.equal(compileCalls, 1);

  // Non-OK HTTP status rejects with TypeError instead of compiling the response body.
  await assert.rejects(
    runCase('http-404', { status: 404, contentType: 'application/octet-stream' }),
    (err) => err instanceof TypeError && /404/.test(err.message),
  );
  assert.equal(streamingCalls, 0);
  assert.equal(compileCalls, 0);

  // Corrupt Wasm bytes with application/wasm reject with CompileError (no fallback).
  await assert.rejects(
    runCase('invalid-wasm', { contentType: 'application/wasm', body: Buffer.from([1, 2, 3, 4]) }),
    (err) => err instanceof WebAssembly.CompileError,
  );
  assert.equal(streamingCalls, 1);
  assert.equal(compileCalls, 0);

  // Mid-stream read error rejects with TypeError without retrying on a disturbed body.
  await assert.rejects(
    runCase('stream-abort', { contentType: 'application/wasm', abort: true }),
    (err) => err instanceof TypeError,
  );
  assert.equal(streamingCalls, 1);
  assert.equal(compileCalls, 0);
} finally {
  globalThis.fetch = originalFetch;
  WebAssembly.compileStreaming = originalCompileStreaming;
  WebAssembly.compile = originalCompile;
  server.closeAllConnections?.();
  await new Promise((resolve) => server.close(resolve));
}
