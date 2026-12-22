import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const main = path.join(import.meta.dirname, 'main.js');
const wasm = path.join(import.meta.dirname, 'a.wasm');
const wasmSourceId = `${wasm}?phase=source`;

const resolveCalls: Record<string, unknown> = {};
const loadCalls: Record<string, unknown> = {};
const transformCalls: Record<string, unknown> = {};
let loadedId: string | undefined;

// Hooks see the phase of a module like its import attributes: `rawId` has no marker, and `phase`
// or `importerPhase` gives the phase.
export default defineTest({
  config: {
    input: main,
    // The `fs` strategy makes the source module import `node:fs`.
    platform: 'node',
    experimental: { wasmSourcePhase: 'fs' },
    plugins: [
      {
        name: 'test-plugin',
        resolveId(source, importer, options) {
          const { importerRawId, importerPhase } = options;
          // The boolean that the binding sends is not part of the options.
          const keys = Object.keys(options).filter((key) => key.startsWith('importer'));
          resolveCalls[source] = { importer, importerRawId, importerPhase, keys };
        },
        load(id, { rawId, phase }) {
          loadCalls[id] = { rawId, phase };
        },
        async transform(_code, id, { rawId, phase }) {
          transformCalls[id] = { rawId, phase };
          if (id === main) {
            // An object id with `phase: 'source'` loads the source module.
            const info = await this.load({ id: { rawId: wasm, phase: 'source' } });
            loadedId = info.id;
            expect(info.description).toMatch(/WebAssembly\.Module/);
            // An object importer with `phase: 'source'` reaches `resolveId` as the source module.
            await this.resolve(
              './from-object-importer',
              { rawId: wasm, phase: 'source' },
              { skipSelf: false },
            );
          }
        },
      },
    ],
  },
  afterTest() {
    expect(loadedId).toBe(wasmSourceId);
    expect(loadCalls[main]).toEqual({ rawId: main, phase: 'evaluation' });
    expect(loadCalls[wasmSourceId]).toEqual({ rawId: wasm, phase: 'source' });
    expect(transformCalls[main]).toEqual({ rawId: main, phase: 'evaluation' });
    expect(transformCalls[wasmSourceId]).toEqual({ rawId: wasm, phase: 'source' });
    // Resolution does not depend on the phase, so `resolveId` gets only the phase of the importer.
    expect(resolveCalls['./a.wasm']).toEqual({
      importer: main,
      importerRawId: main,
      importerPhase: 'evaluation',
      keys: ['importerRawId', 'importerAttributes', 'importerPhase'],
    });
    for (const source of ['node:fs', './from-object-importer']) {
      expect(resolveCalls[source]).toEqual({
        importer: wasmSourceId,
        importerRawId: wasm,
        importerPhase: 'source',
        keys: ['importerRawId', 'importerAttributes', 'importerPhase'],
      });
    }
  },
});
