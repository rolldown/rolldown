import { execFile } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { promisify } from 'node:util';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const loadCalls: unknown[] = [];

// `foo.wasm` resolves to the virtual module `\0foo.wasm`. The builtin loader reads the file of a
// source module from disk, so the plugin loads the source module of `\0foo.wasm` itself, from the
// content of `foo.wasm` in this directory.
export default defineTest({
  config: {
    output: { entryFileNames: '[name].mjs' },
    plugins: [
      {
        name: 'virtual-wasm',
        resolveId(source) {
          if (source === 'foo.wasm') {
            return '\0foo.wasm';
          }
        },
        load(id, { rawId, phase }) {
          if (rawId !== '\0foo.wasm') {
            return;
          }
          loadCalls.push({ id, rawId, phase });
          if (phase === 'source') {
            const base64 = readFileSync(path.join(import.meta.dirname, 'foo.wasm')).toString(
              'base64',
            );
            return `export default new WebAssembly.Module(Uint8Array.from(atob(${JSON.stringify(base64)}), (c) => c.charCodeAt(0)));`;
          }
        },
      },
    ],
  },
  async afterTest() {
    // Nothing imports `\0foo.wasm` in the evaluation phase, so only its source module is loaded.
    expect(loadCalls).toEqual([
      { id: '\0foo.wasm?phase=source', rawId: '\0foo.wasm', phase: 'source' },
    ]);
    const { stdout } = await promisify(execFile)(process.execPath, [
      path.join(import.meta.dirname, 'dist/main.mjs'),
    ]);
    expect(stdout.trim()).toBe('3');
  },
});
