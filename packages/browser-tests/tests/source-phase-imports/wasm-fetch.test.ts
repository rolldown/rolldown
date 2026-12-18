import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { chromium, type Browser } from 'playwright';
import type * as Rolldown from 'rolldown';
import { afterAll, expect, test } from 'vitest';

async function loadRolldown(): Promise<typeof Rolldown> {
  if (process.env.ROLLDOWN_BROWSER_TESTS_USE_WASI === '1') {
    // In Browser CI (`reusable-browser.yml`), only the WASI build exists (inside `packages/browser/dist`).
    // Loading it directly avoids setting `NAPI_RS_NATIVE_LIBRARY_PATH`, which would collide with `vp` / `vitest`.
    const browserPkgEntry = path.resolve(import.meta.dirname, '../../../browser/dist/index.mjs');
    return (await import(
      /* @vite-ignore */ pathToFileURL(browserPkgEntry).href
    )) as typeof Rolldown;
  }
  return await import('rolldown');
}

// (module (func (export "add") (param i32 i32) (result i32) (i32.add (local.get 0) (local.get 1))))
const ADD_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01,
  0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00, 0x0a, 0x09,
  0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
]);

// (module (func (export "mul") (param i32 i32) (result i32) (i32.mul (local.get 0) (local.get 1))))
const MUL_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01,
  0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x07, 0x01, 0x03, 0x6d, 0x75, 0x6c, 0x00, 0x00, 0x0a, 0x09,
  0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6c, 0x0b,
]);

const WASM_CONTENT_TYPES: Record<string, string> = {
  streaming: 'application/wasm',
  'mixed-case': 'Application/Wasm',
  fallback: 'application/octet-stream',
  'mime-params': 'application/wasm; charset=utf-8',
};

// Served as raw HTML so the browser executes native `import()` directly without Vitest's module
// runner rewriting dynamic imports inside `page.evaluate`.
const HARNESS_HTML = `<!doctype html>
<html>
<body>
<script type="module">
  const originalCompileStreaming = WebAssembly.compileStreaming;
  const originalCompile = WebAssembly.compile;

  window.__runWasmFetchMode = async (mode) => {
    let streamingCalls = 0;
    let compileCalls = 0;

    WebAssembly.compileStreaming = (...args) => {
      streamingCalls += 1;
      return originalCompileStreaming.apply(WebAssembly, args);
    };
    WebAssembly.compile = (...args) => {
      compileCalls += 1;
      return originalCompile.apply(WebAssembly, args);
    };

    try {
      const mod = await import('/' + mode + '/main.js');
      const addInstance = await WebAssembly.instantiate(mod.addMod);
      const sameAdd = (await mod.loadAdd()) === mod.addMod;
      const mulMod = await mod.loadMul();
      const mulInstance = await WebAssembly.instantiate(mulMod);

      return {
        isAddModule: mod.addMod instanceof WebAssembly.Module,
        sameAdd,
        addResult: addInstance.exports.add(1, 2),
        isMulModule: mulMod instanceof WebAssembly.Module,
        mulResult: mulInstance.exports.mul(3, 4),
        streamingCalls,
        compileCalls,
      };
    } finally {
      WebAssembly.compileStreaming = originalCompileStreaming;
      WebAssembly.compile = originalCompile;
    }
  };
</script>
</body>
</html>`;

interface ModeResult {
  isAddModule: boolean;
  sameAdd: boolean;
  addResult: number;
  isMulModule: boolean;
  mulResult: number;
  streamingCalls: number;
  compileCalls: number;
}

const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('fetch wasm source phase output runs in Chrome', async () => {
  const root = mkdtempSync(path.join(tmpdir(), 'rolldown-wasm-source-phase-chrome-'));
  tempDirs.push(root);

  writeFileSync(path.join(root, 'add.wasm'), ADD_WASM);
  writeFileSync(path.join(root, 'mul.wasm'), MUL_WASM);
  writeFileSync(
    path.join(root, 'main.js'),
    [
      "import source addMod from './add.wasm';",
      'export { addMod };',
      "export const loadAdd = () => import.source('./add.wasm');",
      "export const loadMul = () => import.source('./mul.wasm');",
      '',
    ].join('\n'),
  );

  const { rolldown } = await loadRolldown();
  const distDir = path.join(root, 'dist');
  const bundle = await rolldown({
    cwd: root,
    input: path.join(root, 'main.js'),
    platform: 'browser',
    experimental: {
      wasmSourcePhase: 'fetch',
    },
    onwarn(warning, defaultHandler) {
      if (warning.code === 'INEFFECTIVE_DYNAMIC_IMPORT') return;
      defaultHandler(warning);
    },
  });

  let outputs;
  try {
    ({ output: outputs } = await bundle.write({
      dir: distDir,
      format: 'esm',
    }));
  } finally {
    await bundle.close();
  }

  const chunks = outputs.filter((item) => item.type === 'chunk');
  const allChunkCode = chunks.map((chunk) => chunk.code).join('\n');
  expect(allChunkCode).toContain('fetch(');
  expect(allChunkCode).toMatch(/assets\/add-[\w-]+\.wasm/);
  expect(allChunkCode).toMatch(/assets\/mul-[\w-]+\.wasm/);
  expect(allChunkCode).not.toMatch(/import\s+source\b/);
  expect(allChunkCode).not.toContain('readFileSync');

  const server: Server = createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;
    if (pathname === '/' || pathname === '/index.html') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(HARNESS_HTML);
      return;
    }

    const match = /^\/([^/]+)\/(.+)$/.exec(pathname);
    const wasmContentType = match ? WASM_CONTENT_TYPES[match[1]] : undefined;
    if (!match || !wasmContentType) {
      res.writeHead(404);
      res.end('Not found');
      return;
    }

    const filePath = path.resolve(distDir, match[2]);
    if (!filePath.startsWith(distDir + path.sep)) {
      res.writeHead(403);
      res.end('Forbidden');
      return;
    }

    try {
      const body = readFileSync(filePath);
      const contentType = filePath.endsWith('.wasm')
        ? wasmContentType
        : 'text/javascript; charset=utf-8';
      res.writeHead(200, { 'Content-Type': contentType });
      res.end(body);
    } catch {
      res.writeHead(404);
      res.end('Not found');
    }
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;

  let browser: Browser | undefined;
  try {
    browser = await chromium.launch({
      headless: true,
      // CI uses the runner's system Chrome: closer to what real users run, and skips the browser
      // download. Locally, Playwright's pinned Chromium keeps versions stable.
      channel: process.env.CI ? 'chrome' : undefined,
    });

    const page = await browser.newPage();
    const pageErrors: Error[] = [];
    page.on('pageerror', (error) => {
      pageErrors.push(error);
    });

    await page.goto(`http://127.0.0.1:${port}/index.html`);

    const userAgent = await page.evaluate(() => navigator.userAgent);
    // CI runs the runner's system Chrome, which drifts with the runner image, so record it.
    console.log(userAgent);

    for (const [mode, expectedCalls] of [
      ['streaming', { streamingCalls: 2, compileCalls: 0 }],
      ['mixed-case', { streamingCalls: 2, compileCalls: 0 }],
      ['fallback', { streamingCalls: 0, compileCalls: 2 }],
      ['mime-params', { streamingCalls: 0, compileCalls: 2 }],
    ] as const) {
      const result = await page.evaluate(
        (m) =>
          (
            window as unknown as { __runWasmFetchMode: (mode: string) => Promise<ModeResult> }
          ).__runWasmFetchMode(m),
        mode,
      );

      expect(result, `mode "${mode}"`).toEqual({
        isAddModule: true,
        sameAdd: true,
        addResult: 3,
        isMulModule: true,
        mulResult: 12,
        ...expectedCalls,
      });
    }

    expect(pageErrors).toEqual([]);
  } finally {
    await browser?.close();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
