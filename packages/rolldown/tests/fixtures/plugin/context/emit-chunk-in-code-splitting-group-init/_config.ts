import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

let referenceId: string;
let fileName: string;

export default defineTest({
  config: {
    input: 'main.js',
    output: {
      format: 'es',
      codeSplitting: {
        groups: [{ name: 'manual', test: /emitted\.js$/, entriesAware: true }],
      },
    },
    plugins: [
      {
        name: 'emit-entry',
        buildStart() {
          referenceId = this.emitFile({ type: 'chunk', id: './emitted.js' });
        },
        generateBundle() {
          fileName = this.getFileName(referenceId);
        },
      },
    ],
  },
  afterTest() {
    const stdout = execFileSync(process.execPath, [join(import.meta.dirname, 'dist', fileName)], {
      encoding: 'utf8',
    });
    expect(stdout.trim()).toBe('emitted ran');
  },
});
