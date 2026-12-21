import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    // The default for `platform: 'browser'` is `fetch`.
    platform: 'browser',
    experimental: {
      wasmSourcePhase: 'preserve',
    },
  },
  afterTest: (output) => {
    const [chunk, asset] = output.output;
    expect(chunk.code).toMatch(/import source wasm from "\.\/assets\/add-[\w-]+\.wasm";/);
    expect(asset.type).toBe('asset');
    expect(asset.fileName).toMatch(/^assets\/add-[\w-]+\.wasm$/);
  },
});
