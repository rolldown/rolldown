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
// `pure` gets no init chunk, and `s1` + `s2` coalesce into one init chunk despite `entry_a`
// importing `pure` between them.
assert.deepStrictEqual(initFiles, ['s2.init.js']);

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
    result: ['s1', 4, 's2', 'y'],
    log: ['s1', 's2', 'y', 'entry_a'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_b.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['s1', 's2', 'y'],
    log: ['s1', 's2', 'y', 'entry_b'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_pure.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: [10, 'y'],
    log: ['y', 'entry_pure'],
  },
);
