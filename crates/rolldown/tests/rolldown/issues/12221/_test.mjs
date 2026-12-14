import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

for (const name of ['entry1', 'entry2']) {
  const entry = fileURLToPath(new URL(`./dist/${name}.js`, import.meta.url));
  assert.equal(execFileSync(process.execPath, [entry], { encoding: 'utf8' }).trim(), '1');
}
