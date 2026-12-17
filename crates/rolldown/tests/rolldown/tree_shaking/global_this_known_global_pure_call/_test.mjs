import assert from 'node:assert/strict';

let getterCalls = 0;
Object.defineProperty(globalThis, 'customGetter', {
  configurable: true,
  get() {
    getterCalls += 1;
    return 'custom';
  },
});

const mod = await import('./dist/main.js');
delete globalThis.customGetter;

assert.deepEqual(mod.Used, { _tag: 'String' });
assert.equal(getterCalls, 1);
