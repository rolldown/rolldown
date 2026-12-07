import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';

const url = JSON.stringify(new URL('./dist/app.js', import.meta.url).href);
const script = `const mod = await import(${url}); console.log(JSON.stringify({ order: globalThis.order, result: mod.result }));`;
const actual = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
);

assert.deepEqual(actual, {
  order: ['setup', 'check true', 'origin', 'app 3 true'],
  result: [3, true],
});

const appCode = readFileSync(new URL('./dist/app.js', import.meta.url), 'utf8');
assert.doesNotMatch(appCode, /\binit_origin\b/, 'app.js should not directly import init_origin');
