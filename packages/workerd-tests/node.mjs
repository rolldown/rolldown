// Runs the `rolldown` command of `packages/workerd` in Node.js, as StackBlitz does, on a project on
// disk whose `rolldown` is this package. Output equal to native Rolldown.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import * as fs from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';

import { here } from './fixtures.mjs';

const project = {
  'package.json': '{ "type": "module" }',
  'rolldown.config.ts': [
    "import { defineConfig } from 'rolldown';",
    "import { replacePlugin } from 'rolldown/plugins';",
    'const input: string = "src/main.tsx";',
    'export default defineConfig({',
    '  input,',
    "  external: ['react/jsx-runtime'],",
    '  plugins: [replacePlugin({ __NAME__: \'"app"\' })],',
    '  output: { sourcemap: true },',
    '});',
  ].join('\n'),
  'tsconfig.json': '{ "compilerOptions": { "jsx": "react-jsx", "paths": { "@/*": ["./src/*"] } } }',
  'src/main.tsx': [
    "import { size } from '@/util';",
    "import data from './data.json';",
    'export const app = <p title={__NAME__}>{size(data.items)}</p>;',
    "export const lazy = () => import('./lazy');",
  ].join('\n'),
  'src/util.ts': 'export const size = (items: number[]): number => items.length;',
  'src/data.json': '{ "items": [1, 2, 3] }',
  'src/lazy.ts': "export default 'lazy' as string;",
};

const root = fs.realpathSync(fs.mkdtempSync(path.join(tmpdir(), 'rolldown-workerd-')));
after(() => fs.rmSync(root, { recursive: true, force: true }));

function runCli(rolldownPackage, args, nodeArgs = []) {
  const cwd = fs.mkdtempSync(path.join(root, 'app-'));
  for (const [file, code] of Object.entries(project)) {
    fs.mkdirSync(path.dirname(path.join(cwd, file)), { recursive: true });
    fs.writeFileSync(path.join(cwd, file), code);
  }
  fs.mkdirSync(path.join(cwd, 'node_modules'));
  const link = path.join(cwd, 'node_modules/rolldown');
  fs.symlinkSync(path.resolve(here, '..', rolldownPackage), link, 'junction');
  const { status, stdout, stderr } = spawnSync(
    process.execPath,
    [...nodeArgs, path.join(link, 'bin/cli.mjs'), ...args],
    { cwd, encoding: 'utf8', timeout: 30_000 },
  );
  return { dist: path.join(cwd, 'dist'), status, output: stdout + stderr };
}

function readDist({ dist, status, output }) {
  assert.equal(status, 0, output);
  return fs.readdirSync(dist).map((file) => [file, fs.readFileSync(path.join(dist, file), 'utf8')]);
}

const nativeDist = readDist(runCli('rolldown', ['-c']));

test('rolldown -c: output equals native', () => {
  assert.deepEqual(readDist(runCli('workerd', ['-c'])), nativeDist);
});

test('rolldown -c without `fstat` for the standard streams, as in WebContainer', () => {
  const preload = `data:text/javascript,${encodeURIComponent(`
    import fs from 'node:fs';
    const { fstatSync } = fs;
    fs.fstatSync = (fd, ...args) => {
      if (fd <= 2) throw Object.assign(new Error('EBADF'), { code: 'EBADF' });
      return fstatSync(fd, ...args);
    };
  `)}`;
  assert.deepEqual(readDist(runCli('workerd', ['-c'], ['--import', preload])), nativeDist);
});

test('rolldown -c --watch fails', () => {
  const { status, output } = runCli('workerd', ['-c', '--watch']);
  assert.equal(status, 1, output);
  assert.match(output, /no watch mode/);
});
