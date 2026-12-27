import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const distDir = path.join(import.meta.dirname, 'dist');
const files = fs.readdirSync(distDir);
assert.equal(
  files.some((f) => f.includes('barrel')),
  false,
  `Expected no barrel chunk, got: ${files.join(', ')}`,
);

for (const name of ['a', 'b', 'c']) {
  const entry = JSON.stringify(new URL(`./dist/${name}.js`, import.meta.url).href);
  const script = `await import(${entry}); console.log(JSON.stringify(globalThis.__log));`;
  const log = JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
  assert.deepEqual(log, ['impl', `${name}:1`], name);
}
