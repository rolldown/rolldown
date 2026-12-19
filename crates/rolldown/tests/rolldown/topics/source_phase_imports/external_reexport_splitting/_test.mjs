import assert from 'node:assert/strict';
import * as entry1 from './dist/entry1.js';
import * as entry2 from './dist/entry2.js';

assert.ok(entry1.addModule instanceof WebAssembly.Module);
assert.equal(entry1.addModule, entry1.addSource);
assert.equal(entry1.addModule, entry1.getLocalShared());
assert.equal(entry1.addModule, entry2.addModule);
assert.equal(entry1.addSource, entry2.addSource);
assert.equal(entry1.getLocalShared(), entry2.getLocalShared());

const [param, mod] = entry1.checkShadow(1);
assert.equal(param, 1);
assert.equal(mod, entry1.addModule);

const [w1, w2] = entry1.getEntryWasms();
assert.ok(w1 instanceof WebAssembly.Module);
assert.equal(w1, w2);
assert.equal(new WebAssembly.Instance(w1).exports.add(2, 3), 5);
