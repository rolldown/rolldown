import assert from 'node:assert/strict';
import a from './a.cjs';
import './observer.cjs';
import b from './b.cjs';

assert.equal(a.b, b);
assert.equal(b.a, a);
assert.equal(b.partial, undefined);
assert.equal(b.a.name, 'a');
assert.equal(a.b.name, 'b');
