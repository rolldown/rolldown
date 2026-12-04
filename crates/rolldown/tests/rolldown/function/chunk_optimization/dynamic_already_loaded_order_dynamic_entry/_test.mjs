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
      `globalThis.orderDynamicEntryLog = []; await import(${JSON.stringify(pathToFileURL(path.join(import.meta.dirname, 'dist', `${entry}.js`)).href)}); console.log(JSON.stringify(globalThis.orderDynamicEntryLog));`,
    ],
    { encoding: 'utf8' },
  ).trim();

assert.equal(run('e1'), '["c","z"]');
assert.equal(run('e3'), '["c"]');
