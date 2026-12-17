import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

function runEntries(first, second) {
  const preload = new URL(`./dist/${first}.js`, import.meta.url);
  const entry = fileURLToPath(new URL(`./dist/${second}.js`, import.meta.url));
  return execFileSync(process.execPath, ['--import', preload.href, entry], {
    encoding: 'utf8',
  }).trim();
}

assert.equal(runEntries('separate-babel', 'separate-node'), 'js: false\nmjs: inner');
assert.equal(runEntries('shared-left', 'shared-right'), 'js: false\nmjs: inner');
