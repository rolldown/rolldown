import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    // The extension of the file does not decide the type of its source module.
    moduleTypes: { '.wasm': 'binary' },
    plugins: [
      {
        name: 'load-source',
        load(_id, { phase }) {
          // No `moduleType`: the code that a plugin gives for a source module is JavaScript.
          if (phase === 'source') return 'export default "source";';
        },
      },
    ],
  },
  afterTest: () => {
    const result = spawnSync(process.execPath, [path.join(import.meta.dirname, 'dist/main.js')], {
      encoding: 'utf8',
    });
    expect(result.stdout).toBe('source\n');
    expect(result.status).toBe(0);
  },
});
