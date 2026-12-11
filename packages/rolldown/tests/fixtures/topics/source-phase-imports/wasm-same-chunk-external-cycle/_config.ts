import { execFile } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import path from 'node:path';
import { promisify } from 'node:util';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.js',
    platform: 'node',
    external: ['./peer.js'],
    output: {
      dir: 'dist',
      format: 'es',
    },
  },
  async afterTest(output) {
    const mainChunk = output.output.find((item) => item.type === 'chunk');
    expect(mainChunk?.type).toBe('chunk');
    if (mainChunk?.type === 'chunk') {
      expect(mainChunk.code).not.toContain('add_exports');
      expect(mainChunk.code).not.toContain('__exportAll');
      expect(mainChunk.code).not.toContain('.then((m) => m.default)');
      expect(mainChunk.code).toContain('Promise.resolve().then().then(() => add_default)');
    }

    const distDir = path.join(import.meta.dirname, 'dist');
    copyFileSync(path.join(import.meta.dirname, 'peer.js'), path.join(distDir, 'peer.js'));
    const { stdout } = await promisify(execFile)(process.execPath, [path.join(distDir, 'main.js')]);
    expect(stdout.trim()).toBe('ok');
  },
});
