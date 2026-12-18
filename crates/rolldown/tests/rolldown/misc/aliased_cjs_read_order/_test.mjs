import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const entry =
  globalThis.__configName === 'cjs'
    ? createRequire(import.meta.url)('./dist/main.js')
    : await import('./dist/main.js');
const lazy = await entry.load();
assert.deepEqual(Object.keys(lazy), ['a', 'b', 'live', 'update', 'z']);
assert.equal(Reflect.deleteProperty(lazy, 'live'), false);
lazy.update();
assert.equal(lazy.live, 1);
for (const ns of [entry, lazy]) {
  assert.deepEqual([ns.a, ns.b, ns.z], [false, true, false]);
}
