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

const entryA = JSON.stringify(new URL('./dist/a.js', import.meta.url).href);
const scriptA = `const mod = await import(${entryA}); console.log(JSON.stringify({ log: globalThis.__log, result: mod.result }));`;
const resultA = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', scriptA], { encoding: 'utf8' }),
);
assert.deepEqual(resultA, { log: ['init', 'impl:ready'], result: 'ready' });
