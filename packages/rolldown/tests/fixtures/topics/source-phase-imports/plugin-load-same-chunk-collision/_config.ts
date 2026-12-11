import * as fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?phase=source';
const codeSplitting = {
  groups: [
    { name: 'shared', test: /shared\.js$/ },
    { name: 'main', test: /main\.js|state\.js|(unit|ext|ext-ns|catch)\.wasm/ },
  ],
};

export default defineTest({
  config: {
    input: { main: './main.js', other: './other.js' },
    platform: 'node',
    plugins: [
      {
        name: 'load-same-chunk-collision',
        resolveId(source, importer) {
          if (source.endsWith('.wasm')) return path.resolve(path.dirname(importer!), source);
        },
        load(id) {
          if (id.endsWith(`unit.wasm${MARKER}`))
            return "export { source as default } from './shared.js';";
          if (id.endsWith(`ext.wasm${MARKER}`))
            return "export { readFileSync as default } from 'node:fs';";
          if (id.endsWith(`ext-ns.wasm${MARKER}`))
            return "import * as fsNs from 'node:fs'; export { fsNs as default };";
          if (id.endsWith(`catch.wasm${MARKER}`)) {
            return "import { setSelfPromise } from './state.js'; try { throw 1; } catch (e) { var e = 'inner'; const inner = e; setSelfPromise(import.source('./catch.wasm').then((outer) => ({ inner, outer }))); } export default e;";
          }
        },
      },
    ],
    output: [
      {
        dir: 'dist/esm',
        format: 'es',
        entryFileNames: '[name].mjs',
        chunkFileNames: '[name].mjs',
        codeSplitting,
      },
      {
        dir: 'dist/strict',
        format: 'es',
        strictExecutionOrder: true,
        entryFileNames: '[name].mjs',
        chunkFileNames: '[name].mjs',
        codeSplitting,
      },
      {
        dir: 'dist/cjs',
        format: 'cjs',
        entryFileNames: '[name].cjs',
        chunkFileNames: '[name].cjs',
        codeSplitting,
      },
    ],
  },
  afterTest: async (outputs) => {
    for (const [i, { dir, ext }] of [
      { dir: 'dist/esm', ext: 'mjs' },
      { dir: 'dist/strict', ext: 'mjs' },
      { dir: 'dist/cjs', ext: 'cjs' },
    ].entries()) {
      const impl = outputs[i].output.find(
        (item) => item.type === 'chunk' && item.code.includes('loadReexport'),
      );
      expect(impl?.type).toBe('chunk');
      if (impl?.type === 'chunk') {
        for (const name of ['unit_exports', 'ext_exports', 'ext_ns_exports', 'catch_exports']) {
          expect(impl.code).not.toContain(name);
        }
      }
      const mod = await import(
        pathToFileURL(path.join(import.meta.dirname, dir, `main.${ext}`)).href
      );
      const other = await import(
        pathToFileURL(path.join(import.meta.dirname, dir, `other.${ext}`)).href
      );
      expect(await mod.loadReexport()).toBe(other.source);
      expect(await mod.loadExternal()).toEqual({
        ext: fs.readFileSync,
        extAgain: fs.readFileSync,
        matchesStatic: true,
      });
      expect(await mod.loadCatchSelf()).toEqual({
        e: undefined,
        selfResult: { inner: 'inner', outer: undefined },
      });
    }
  },
});
