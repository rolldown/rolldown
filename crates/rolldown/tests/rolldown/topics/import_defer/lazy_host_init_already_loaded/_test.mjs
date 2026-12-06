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
// `b` and `c` never get init chunks because `b`'s chunk already transitively loads `shared` before
// `c` and `shared` are imported.
assert.deepStrictEqual(initFiles, ['a1.init.js', 'a2.init.js']);

function runStandalone(entryFile, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// `a2` MUST stay after `b` even though `a2` lives in `a1`'s earlier host chunk.
assert.deepStrictEqual(
  runStandalone(
    'entry_1.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['a1', 'b', 'a2', 'c', 'shared'],
    log: ['a1', 'shared', 's', 'b:s', 'a2', 'c:s', 'entry_1'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_2.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: ['a1', 'a2', 's', 'shared'],
    log: ['a1', 'a2', 'shared', 's', 'entry_2'],
  },
);
