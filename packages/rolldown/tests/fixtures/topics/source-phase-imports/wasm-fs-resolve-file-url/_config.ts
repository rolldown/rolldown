import { execFile } from 'node:child_process';
import path from 'node:path';
import { promisify } from 'node:util';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// The default file URL needs `import.meta.url`, which `cjs` output has only with `platform: 'node'`.
// A `resolveFileUrl` hook gives the URL here, so the `fs` strategy works without it.
export default defineTest({
  config: {
    platform: 'neutral',
    external: ['node:fs'],
    experimental: { wasmSourcePhase: 'fs' },
    output: { format: 'cjs', entryFileNames: '[name].cjs' },
    plugins: [
      {
        name: 'file-url',
        resolveFileUrl({ fileName }) {
          return `require("node:url").pathToFileURL(__dirname + "/" + ${JSON.stringify(fileName)}).href`;
        },
      },
    ],
  },
  async afterTest(output) {
    expect(output.output[0].code).toContain('require("node:url").pathToFileURL(__dirname');
    const { stdout } = await promisify(execFile)(process.execPath, [
      path.join(import.meta.dirname, 'dist/main.cjs'),
    ]);
    expect(stdout.trim()).toBe('3');
  },
});
