import fs from 'node:fs';
import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const dist = path.join(import.meta.dirname, 'dist');

export default defineTest({
  config: {
    input: 'main.js',
    preserveEntrySignatures: 'allow-extension',
    output: {
      assetFileNames: '[name][extname]',
      codeSplitting: {
        includeDependenciesRecursively: false,
        groups: [{ name: 'group', test: /[\\/][ab]\.js$/ }],
      },
    },
    plugins: [
      {
        name: 'test-plugin',
        buildStart() {
          // The optimizer keeps the facade at `chunks/fixed-a.js`, so the asset `chunks`
          // and the facade need `chunks` as a file and as a directory.
          this.emitFile({
            type: 'chunk',
            id: './a.js',
            fileName: 'chunks/fixed-a.js',
            preserveSignature: 'allow-extension',
          });
          this.emitFile({ type: 'chunk', id: './b.js', preserveSignature: 'allow-extension' });
          this.emitFile({ type: 'asset', name: 'chunks', source: 'asset' });
        },
      },
    ],
  },
  beforeTest() {
    fs.rmSync(dist, { recursive: true, force: true });
  },
  afterTest() {
    expect.unreachable('write() must report the conflict');
  },
  catchError(e: any) {
    expect(e.errors).toHaveLength(1);
    expect(e.errors[0]).toMatchObject({ code: 'FILE_NAME_CONFLICT' });
    expect(e.message).toContain(
      'The emitted file chunks conflicts with the emitted file chunks/fixed-a.js, which needs chunks to be a directory.',
    );
    // The build reports the conflict before it writes any file.
    expect(fs.existsSync(dist)).toBe(false);
  },
});
