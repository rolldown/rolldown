import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const run = (name) =>
  execFileSync(process.execPath, [fileURLToPath(new URL(name, import.meta.url))], {
    encoding: 'utf8',
  });

for (const entry of ['entry1', 'entry2', 'entry3']) {
  assert.equal(run(`./dist/${entry}.js`), run(`./${entry}.mjs`));
}
