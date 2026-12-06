import assert from 'node:assert';
import { execFileSync } from 'node:child_process';

function runStandalone(entryFile, setup, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; ${setup} const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// Promise-gate check: `a` must run while `b` is suspended at `await` to resolve `__finishB`.
assert.deepStrictEqual(
  runStandalone(
    'eager.js',
    'globalThis.__useGate = true;',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: [1, 2, 1],
    log: ['b-start', 'a', 'b-end'],
  },
);

// Deferred entry check: `a` stays deferred until `read()` while `later` prepares async `b`.
assert.deepStrictEqual(
  runStandalone(
    'defer.js',
    'globalThis.__useGate = false;',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  {
    atLoad: ['b-start', 'b-end'],
    value: [2, 1],
    log: ['b-start', 'b-end', 'a'],
  },
);
