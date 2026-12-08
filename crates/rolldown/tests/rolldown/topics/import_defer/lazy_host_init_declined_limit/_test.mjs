import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.join(dir, 'dist');
if (globalThis.__configName !== 'cjs') {
  const initFiles = fs.readdirSync(distDir).filter((f) => f.includes('.init'));
  assert.deepStrictEqual(initFiles, []);
}

function runStandalone(entryFile, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// `a` must run before `x` (and neither should run before `w` and `m0`).
assert.deepStrictEqual(
  runStandalone(
    'entry1.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['m0', ['w', 'a'], 'x'],
    log: ['w', 'm0', 'a', 'm1', 'x', 'm2', 'entry1'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_defer.js',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  {
    atLoad: [],
    value: ['a', 'x'],
    log: ['a', 'x'],
  },
);
