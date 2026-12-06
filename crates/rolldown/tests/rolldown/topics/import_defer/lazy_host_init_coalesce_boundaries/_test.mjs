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
  runStandalone('entry_rev_1.js', 'console.log(JSON.stringify(globalThis.__initLog));'),
  ['r1', 'r2', 'y', 'entry_rev_1'],
);

assert.deepStrictEqual(
  runStandalone('entry_rev_2.js', 'console.log(JSON.stringify(globalThis.__initLog));'),
  ['r2', 'r1', 'y', 'entry_rev_2'],
);

assert.deepStrictEqual(
  runStandalone('entry_sub_1.js', 'console.log(JSON.stringify(globalThis.__initLog));'),
  ['p1', 'p2', 'y', 'entry_sub_1'],
);

// `p2` is deferred in `entry_sub_2`: it must NOT run when `entry_sub_2` loads.
assert.deepStrictEqual(
  runStandalone(
    'entry_sub_2.js',
    'const atLoad = [...globalThis.__initLog]; const p2 = mod.readP2(); console.log(JSON.stringify({ atLoad, p2, log: globalThis.__initLog }));',
  ),
  {
    atLoad: ['p1', 'y', 'entry_sub_2'],
    p2: 'p2',
    log: ['p1', 'y', 'entry_sub_2', 'p2'],
  },
);

assert.deepStrictEqual(
  runStandalone(
    'entry_defer.js',
    'const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));',
  ),
  {
    atLoad: [],
    value: ['r1', 'r2', 'p1', 'p2'],
    log: ['r1', 'r2', 'p1', 'p2', 'deferred'],
  },
);
