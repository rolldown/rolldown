import fs from 'node:fs';
import vm from 'node:vm';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?rolldown-source';

export default defineTest({
  config: {
    input: './main.js',
    // The builtin loader has no strategy for `iife`, but a user plugin can load the source.
    platform: 'browser',
    output: { format: 'iife' },
    plugins: [
      {
        name: 'inline-wasm-source',
        load(id) {
          if (!id.endsWith(`.wasm${MARKER}`)) return;
          const bytes = fs.readFileSync(id.slice(0, -MARKER.length));
          return `export default new WebAssembly.Module(new Uint8Array([${[...bytes].join(',')}]));`;
        },
      },
    ],
  },
  afterTest: (output) => {
    const [chunk] = output.output;
    const context: { result?: number } = {};
    vm.runInNewContext(chunk.code, context);
    expect(context.result).toBe(3);
  },
});
