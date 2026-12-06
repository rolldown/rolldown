import assert from 'node:assert/strict';
import fs from 'node:fs';

globalThis.__issue11692Shared = undefined;
await import('./dist/main.js');

const { heavyVal, loadOther, loadPartial } = globalThis.__issue11692Shared;
assert.equal(heavyVal, 'exclusive:shared');
const otherMod = await loadOther();
assert.equal(otherMod.other(), 'other:shared');
const partialMod = await loadPartial();
assert.equal(partialMod.partial(), 'partial:dep');

const code = fs.readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('init_heavy'), `heavy.js should be unwrapped:\n${code}`);
assert.ok(!code.includes('init_exclusive'), `exclusive.js should be unwrapped:\n${code}`);
assert.ok(code.includes('init_shared'), `shared.js must stay wrapped:\n${code}`);
assert.ok(code.includes('init_other'), `other.js must stay wrapped:\n${code}`);
assert.ok(code.includes('init_partial'), `partial.js must stay wrapped:\n${code}`);
assert.ok(code.includes('init_partial_dep'), `partial-dep.js must stay wrapped:\n${code}`);
