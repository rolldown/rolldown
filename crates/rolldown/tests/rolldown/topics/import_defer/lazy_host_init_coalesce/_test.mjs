import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.join(dir, 'dist');
const initFiles = fs.readdirSync(distDir).filter((f) => f.includes('.init'));
if (globalThis.__configName !== 'cjs') {
  assert.strictEqual(initFiles.length, 1, `expected 1 coalesced init chunk, got ${initFiles}`);
}

function runStandalone(entryFile, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

assert.deepStrictEqual(
  runStandalone(
    'entry_a.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['m1:m1', 'm2:m1,m2', 'm3:m1,m2,m3', 'y:m1,m2,m3,y'],
    log: ['m1', 'm2', 'm3', 'y', 'entry_a'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_b.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['m1:m1', 'm2:m1,m2', 'm3:m1,m2,m3', 'y:m1,m2,m3,y'],
    log: ['m1', 'm2', 'm3', 'y', 'entry_b'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_defer.js',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  {
    atLoad: [],
    value: ['m1:m1', 'm2:m1,m2', 'm3:m1,m2,m3'],
    log: ['m1', 'm2', 'm3', 'deferred'],
  },
);
