import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const assetSource = 'asset contents';

export default defineTest({
  config: {
    input: 'src/main.js',
    output: { chunkFileNames: '[name].js' },
    plugins: [
      {
        name: 'emit-asset',
        buildStart() {
          this.emitFile({ type: 'asset', fileName: 'emitted.js', source: assetSource });
        },
      },
    ],
  },
  afterTest() {
    const dist = join(import.meta.dirname, 'dist');
    const main = join(dist, 'main.js');
    const stdout = execFileSync(process.execPath, [main], { encoding: 'utf8' });
    expect(stdout.trim()).toBe('chunk export');
    expect(readFileSync(main, 'utf8')).toContain('import("./emitted2.js")');
    expect(readFileSync(join(dist, 'emitted.js'), 'utf8')).toBe(assetSource);
  },
});
