import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const main = path.join(import.meta.dirname, 'main.js');
const wasm = path.join(import.meta.dirname, 'a.wasm');
const wasmSourceId = `${wasm}?rolldown-source`;

const resolveCalls: Record<string, unknown> = {};
const loadCalls: Record<string, unknown> = {};
const transformCalls: Record<string, unknown> = {};
let loadedId: string | undefined;

// Hooks see the phase of a module like its import attributes: `rawId` has no marker, and a
// boolean gives the phase.
export default defineTest({
  config: {
    input: main,
    // The `fs` strategy makes the source module import `node:fs`.
    platform: 'node',
    experimental: { wasmSourcePhase: 'fs' },
    plugins: [
      {
        name: 'test-plugin',
        resolveId(source, importer, { importerRawId, importerSourcePhase }) {
          resolveCalls[source] = { importer, importerRawId, importerSourcePhase };
        },
        load(id, { rawId, sourcePhase }) {
          loadCalls[id] = { rawId, sourcePhase };
        },
        async transform(_code, id, { rawId, sourcePhase }) {
          transformCalls[id] = { rawId, sourcePhase };
          if (id === main) {
            // An object id with `sourcePhase` loads the source module.
            loadedId = (await this.load({ id: { rawId: wasm, sourcePhase: true } })).id;
            // An object importer with `sourcePhase` reaches `resolveId` as the source module.
            await this.resolve(
              './from-object-importer',
              { rawId: wasm, sourcePhase: true },
              { skipSelf: false },
            );
          }
        },
      },
    ],
  },
  afterTest() {
    expect(loadedId).toBe(wasmSourceId);
    expect(loadCalls[main]).toEqual({ rawId: main, sourcePhase: false });
    expect(loadCalls[wasmSourceId]).toEqual({ rawId: wasm, sourcePhase: true });
    expect(transformCalls[main]).toEqual({ rawId: main, sourcePhase: false });
    expect(transformCalls[wasmSourceId]).toEqual({ rawId: wasm, sourcePhase: true });
    // Resolution does not depend on the phase, so `resolveId` gets only the phase of the importer.
    expect(resolveCalls['./a.wasm']).toEqual({
      importer: main,
      importerRawId: main,
      importerSourcePhase: false,
    });
    for (const source of ['node:fs', './from-object-importer']) {
      expect(resolveCalls[source]).toEqual({
        importer: wasmSourceId,
        importerRawId: wasm,
        importerSourcePhase: true,
      });
    }
  },
});
