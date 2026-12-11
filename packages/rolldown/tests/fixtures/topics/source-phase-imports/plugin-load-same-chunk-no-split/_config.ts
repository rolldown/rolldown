import * as fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?phase=source';
const WASM_EXPR = 'new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0))';

export default defineTest({
  config: {
    input: './main.js',
    platform: 'node',
    plugins: [
      {
        name: 'load-same-chunk-no-split',
        resolveId(source, importer) {
          if (source.endsWith('.wasm') || source.endsWith(`.wasm${MARKER}`)) {
            const [raw, query] = source.split('?');
            return path.resolve(path.dirname(importer!), raw) + (query ? `?${query}` : '');
          }
        },
        load(id) {
          if (id.endsWith(`a.wasm${MARKER}`)) return `export default { tag: 'a' };`;
          if (id.endsWith(`b.wasm${MARKER}`))
            return `export default { tag: 'b' }; export const extra = 42;`;
          if (id.endsWith(`c.wasm${MARKER}`))
            return `export default { tag: 'c' }; export const then = () => { throw new Error('then-assimilated'); };`;
          if (id.endsWith(`d.wasm${MARKER}`))
            return `const w = await Promise.resolve(${WASM_EXPR}); export default w;`;
          if (id.endsWith(`e.wasm${MARKER}`))
            return `export { readFileSync as default } from 'node:fs';`;
          if (id.endsWith(`f.wasm${MARKER}`))
            return `import * as fsNs from 'node:fs'; export { fsNs as default };`;
          if (id.endsWith(`g.wasm${MARKER}`)) {
            return `import { setSelfPromise } from './state.js'; try { throw 1; } catch (e) { var e = 'inner'; const inner = e; setSelfPromise(import.source('./g.wasm').then((outer) => ({ inner, outer }))); } export default e;`;
          }
        },
      },
    ],
    output: { dir: 'dist', format: 'es', entryFileNames: 'main.mjs', codeSplitting: false },
  },
  afterTest: async (output) => {
    const chunk = output.output[0];
    expect(chunk.type).toBe('chunk');
    if (chunk.type === 'chunk') {
      expect(chunk.code).not.toContain('a_exports');
      expect(chunk.code).not.toContain('c_exports');
      expect(chunk.code).not.toContain('d_exports');
      expect(chunk.code).toContain('b_exports');
    }
    const mod = await import(pathToFileURL(path.join(import.meta.dirname, 'dist/main.mjs')).href);
    expect(await mod.loadA()).toEqual({ tag: 'a' });
    expect(await mod.loadBSource()).toEqual({ tag: 'b' });
    expect(await mod.loadBEval()).toMatchObject({ default: { tag: 'b' }, extra: 42 });
    expect(await mod.loadC()).toEqual({ tag: 'c' });

    const dWasm = await mod.loadD();
    expect(dWasm).toBeInstanceOf(WebAssembly.Module);
    let ready = false;
    // oxlint-disable-next-line unicorn/no-thenable
    Object.defineProperty(dWasm, 'then', {
      configurable: true,
      get() {
        if (!ready) throw new Error('tla-source-read-before-setup');
      },
    });
    const pendingD = mod.loadD();
    queueMicrotask(() => {
      ready = true;
    });
    expect(await pendingD).toBe(dWasm);
    delete dWasm.then;

    expect(await mod.loadExternalCollision()).toEqual({
      ext: fs.readFileSync,
      hasReadFileSync: true,
    });
    expect(await mod.loadCatchSelf()).toEqual({
      outer: undefined,
      self: { inner: 'inner', outer: undefined },
    });
  },
});
