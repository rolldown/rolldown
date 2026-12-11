import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?phase=source';

export default defineTest({
  config: {
    input: { main: './main.js', other: './other.js' },
    plugins: [
      {
        name: 'load-same-chunk',
        resolveId(source, importer) {
          if (source.endsWith('.wasm') || source.endsWith(`.wasm${MARKER}`)) {
            const [raw, query] = source.split('?');
            return path.resolve(path.dirname(importer!), raw) + (query ? `?${query}` : '');
          }
        },
        load(id) {
          if (id.endsWith(`a.wasm${MARKER}`))
            return "export { sharedSource as default } from './shared.js';";
          if (id.endsWith(`b.wasm${MARKER}`))
            return 'throw new Error("lazy-cjs-boom"); module.exports = 1;';
          if (id.endsWith(`c.wasm${MARKER}`))
            return "export { bad as default } from './cjs-getter.cjs';";
          if (id.endsWith(`d.wasm${MARKER}`))
            return 'export default { tag: "d" }; export const extra = 42;';
          if (id.endsWith(`e.wasm${MARKER}`)) return 'module.exports = { tag: "e-cjs" };';
          if (id.endsWith(`f.wasm${MARKER}`))
            return "export { sharedDynamicOnly as default } from './shared.js';";
          if (id.endsWith(`g.wasm${MARKER}`))
            return 'export default { tag: "g" }; export const then = () => { throw new Error("then-assimilated"); };';
        },
      },
    ],
    output: {
      dir: 'dist',
      codeSplitting: {
        groups: [
          { name: 'shared', test: /shared\.js$/ },
          { name: 'main', test: /main\.js|[af]\.wasm/ },
        ],
      },
    },
  },
  afterTest: async (output) => {
    const mainChunk = output.output.find(
      (item) => item.type === 'chunk' && item.code.includes('const loadF'),
    );
    expect(mainChunk?.type).toBe('chunk');
    if (mainChunk?.type === 'chunk') {
      for (const name of ['a_exports', 'c_exports', 'f_exports', 'g_exports']) {
        expect(mainChunk.code).not.toContain(name);
      }
      expect(mainChunk.code).toContain('d_exports');
      expect(mainChunk.code).toMatch(
        /Promise\.resolve\(\)\.then\(\)\.then\(\(\) => sharedSource\)/,
      );
      expect(mainChunk.code).toMatch(
        /Promise\.resolve\(\)\.then\(\)\.then\(\(\) => sharedDynamicOnly\)/,
      );
    }

    const mod = await import(pathToFileURL(path.join(import.meta.dirname, 'dist/main.js')).href);
    const other = await import(pathToFileURL(path.join(import.meta.dirname, 'dist/other.js')).href);
    expect(await mod.loadA()).toBe(other.sharedSource);
    expect(mod.readA()).toBe(other.sharedSource);
    await expect(mod.loadB()).rejects.toThrow('lazy-cjs-boom');
    await expect(mod.loadC()).rejects.toThrow('getter-boom');
    expect(await mod.loadDSource()).toBe(mod.readD());
    expect(await mod.loadDEval()).toMatchObject({ default: mod.readD(), extra: 42 });
    expect(await mod.loadE()).toEqual({ tag: 'e-cjs' });
    expect(await mod.loadF()).toBe(other.sharedDynamicOnly);
    expect(await mod.loadG()).toBe(mod.readG());
  },
});
