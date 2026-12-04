import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

// Each entry runs in its own process: the shared chunks run once per process.
const run = (entry) =>
  execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `await import(${JSON.stringify(pathToFileURL(path.join(import.meta.dirname, 'dist', `${entry}.js`)).href)}); console.log(globalThis.order.join(' '));`,
    ],
    { encoding: 'utf8' },
  ).trim();

assert.equal(run('app'), 'r m0 m2 end');
assert.equal(run('twin'), 'r m0 m2 end extra');
