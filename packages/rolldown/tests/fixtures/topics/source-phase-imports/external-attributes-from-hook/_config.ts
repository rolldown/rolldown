import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    experimental: { importAttributes: true },
    plugins: [
      {
        name: 'external-with-attributes',
        resolveId(id) {
          if (id === 'ext') return { id, external: true, attributes: { type: 'wasm' } };
        },
      },
    ],
  },
  afterTest: (output) => {
    const { code } = output.output[0];
    // The attributes that the hook gives the external reach each import of it.
    expect(code).toContain('import source wasm from "ext" with { type: "wasm" };');
    expect(code).toContain('import("ext", { with: { type: "wasm" } })');
    expect(code).toContain('import.source("ext", { with: { type: "wasm" } })');
  },
});
