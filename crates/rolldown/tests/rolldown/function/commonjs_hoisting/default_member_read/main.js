import assert from 'node:assert';
import m from './mod.cjs';

assert.strictEqual(m.a, 1);
assert.strictEqual(m.f(), 'f');
assert.strictEqual(m.g(), 'g');
assert.strictEqual(m.obj.x, 3);
assert.strictEqual(new m.Box(4).get(), 4);
assert.strictEqual(m.next(), 1);
