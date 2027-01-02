import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';

function runEntry(name) {
  const entry = JSON.stringify(new URL(`./dist/${name}.js`, import.meta.url).href);
  const script = `const mod = await import(${entry}); console.log(JSON.stringify({ log: globalThis.__log, x: mod.x }));`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// Barrel with its own side effect must stay included and run after se1.
assert.deepEqual(runEntry('a'), { log: ['se1', 'own-barrel', 'a:x'], x: { name: 'x' } });
// Direct importer runs only se1.
assert.deepEqual(runEntry('b'), { log: ['se1', 'b:x'], x: { name: 'x' } });
// Barrel with a second side-effectful re-export (se2) whose binding is unused must still run se1 then se2.
assert.deepEqual(runEntry('c'), { log: ['se1', 'se2', 'c:x'], x: { name: 'x' } });
// Barrel with a bare side-effect import plus a pure re-export must still run the side-effect import.
const entryD = JSON.stringify(new URL('./dist/d.js', import.meta.url).href);
const scriptD = `const mod = await import(${entryD}); console.log(JSON.stringify({ log: globalThis.__log, pureVal: mod.pureVal }));`;
const resultD = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', scriptD], { encoding: 'utf8' }),
);
assert.deepEqual(resultD, { log: ['side-effect-only', 'd:true'], pureVal: { pure: true } });
// Barrel with an empty destructuring export declaration (`export const {} = ...`) must stay included.
assert.deepEqual(runEntry('e'), {
  log: ['se1', 'empty-destructuring-barrel', 'e:x'],
  x: { name: 'x' },
});
