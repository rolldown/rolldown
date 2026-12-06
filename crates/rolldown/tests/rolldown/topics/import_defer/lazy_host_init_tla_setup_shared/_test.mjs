import assert from 'node:assert';
import { execFileSync } from 'node:child_process';

function runStandalone(entryFile, body) {
  const href = JSON.stringify(new URL(`./dist/${entryFile}`, import.meta.url).href);
  const script = `globalThis.__initLog = []; const mod = await import(${href}); ${body}`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

assert.deepStrictEqual(
  runStandalone(
    'eager.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: [1, 'https://example.com'],
    log: ['startup-begin', 'startup-end', 'setup', 'feature'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'defer.js',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  {
    atLoad: [],
    value: 'https://example.com',
    log: ['feature'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'other.js',
    'console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));',
  ),
  {
    result: 1,
    log: ['startup-begin', 'startup-end', 'setup'],
  },
);
