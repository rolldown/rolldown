import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?phase=source';

export default defineTest({
  config: {
    input: './main.mjs',
    platform: 'node',
    external: (id) => id.endsWith('external.cjs'),
    plugins: [
      {
        name: 'source-reexport-external',
        resolveId(source, importer) {
          if (source.endsWith('.wasm')) return path.resolve(path.dirname(importer!), source);
        },
        load(id) {
          if (id.endsWith(`add.wasm${MARKER}`)) {
            return "export { default } from './external.cjs';";
          }
        },
      },
    ],
    output: [
      {
        dir: 'dist/no-split',
        format: 'cjs',
        entryFileNames: 'main.cjs',
        paths: (id) => (id.endsWith('external.cjs') ? '../../external.cjs' : id),
        codeSplitting: false,
      },
      {
        dir: 'dist/split',
        format: 'cjs',
        entryFileNames: 'main.cjs',
        chunkFileNames: '[name].cjs',
        paths: (id) => (id.endsWith('external.cjs') ? '../../external.cjs' : id),
        codeSplitting: { groups: [{ name: 'same' }] },
      },
    ],
  },
  afterTest: async (outputs) => {
    for (const [i, file] of ['dist/no-split/main.cjs', 'dist/split/main.cjs'].entries()) {
      const chunk = outputs[i].output[0];
      expect(chunk.type).toBe('chunk');
      if (chunk.type === 'chunk') {
        expect(chunk.code).not.toContain('add_exports');
      }
      const mod = await import(pathToFileURL(path.join(import.meta.dirname, file)).href);
      expect(mod.staticTag).toBe('node-default');
      expect(await mod.loadSource()).toBeInstanceOf(WebAssembly.Module);
    }
  },
});
