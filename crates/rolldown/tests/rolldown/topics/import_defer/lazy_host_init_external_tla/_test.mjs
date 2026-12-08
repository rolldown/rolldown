import assert from 'node:assert';
import { execFileSync } from 'node:child_process';

function runStandalone(entryFile, setup, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; ${setup} const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// Promise-gate check: `a` must run while external `ext-tla` is suspended to resolve `__finishExt`.
assert.deepStrictEqual(
  runStandalone(
    'eager.js',
    'globalThis.__useGate = true;',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: [1, 2, 1],
    log: ['ext-start', 'a', 'ext-end', 'b', 'later', 'eager'],
  },
);

// Deferred entry check: `a` and `later` stay deferred until `read()` (and `b` also stays deferred
// in default chunking where entry `b` gets a facade, while `preserveModules` runs entry `b` at load).
const isDefaultChunking = globalThis.__configName === 'default-chunking';
assert.deepStrictEqual(
  runStandalone(
    'defer.js',
    'globalThis.__useGate = false;',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  isDefaultChunking
    ? {
        atLoad: ['ext-start', 'ext-end'],
        value: [2, 1],
        log: ['ext-start', 'ext-end', 'a', 'b', 'later'],
      }
    : {
        atLoad: ['ext-start', 'ext-end', 'b'],
        value: [2, 1],
        log: ['ext-start', 'ext-end', 'b', 'a', 'later'],
      },
);
