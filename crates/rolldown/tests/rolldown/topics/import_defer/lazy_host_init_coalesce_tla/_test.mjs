import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const initFiles = fs
  .readdirSync(path.join(dir, 'dist'))
  .filter((f) => f.includes('.init'))
  .sort();
assert.deepStrictEqual(initFiles, ['t1.init.js', 't2.init.js']);

const href = JSON.stringify(new URL('./dist/entry_eager.js', import.meta.url).href);
const script = `globalThis.__initLog = []; const mod = await import(${href}); console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));`;
const out = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
);
// Native ESM runs `t2` and `y` while `t1` is suspended at `await`.
assert.deepStrictEqual(out, {
  result: ['t1', 't2', 'y'],
  log: ['t1:before', 't2', 'y', 't1:after', 'entry_eager'],
});
