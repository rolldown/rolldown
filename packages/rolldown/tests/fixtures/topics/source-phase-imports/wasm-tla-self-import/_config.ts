import { execFile } from 'node:child_process';
import path from 'node:path';
import { promisify } from 'node:util';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const SOURCE_LOADER = `const pending = import.source('./add.wasm');
await 0;
const wasm = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
pending.then((actual) => {
  if (actual !== wasm) process.exitCode = 1;
  else console.log('self-ok');
}, (e) => { console.error(e); process.exitCode = 1; });
export default wasm;`;

export default defineTest({
  config: {
    input: './main.js',
    platform: 'node',
    plugins: [
      {
        name: 'load-tla-self-import-source',
        load(id, options) {
          if (options?.phase === 'source' && id.endsWith('add.wasm?phase=source')) {
            return SOURCE_LOADER;
          }
        },
      },
    ],
    output: { dir: 'dist', format: 'es' },
  },
  async afterTest(output) {
    const sourceChunk = output.output.find(
      (item) => item.type === 'chunk' && item.code.includes('self-ok'),
    );
    expect(sourceChunk?.type).toBe('chunk');
    if (sourceChunk?.type === 'chunk') {
      expect(sourceChunk.code).not.toContain('Promise.resolve().then(() => wasm)');
      expect(sourceChunk.code).toMatch(/import\(["']\.\/[^"']+["']\)\.then\(\(m\) => m\.default\)/);
    }
    const { stdout } = await promisify(execFile)(process.execPath, [
      path.join(import.meta.dirname, 'dist', 'main.js'),
    ]);
    expect(stdout.trim().split('\n').toSorted()).toEqual(['outer-ok', 'self-ok']);
  },
});
