import assert from 'node:assert/strict';

const { read } = await import('./dist/main.js');
const originalDefineProperty = Object.defineProperty;
const writes = [];
Object.defineProperty = function (target, property, descriptor) {
  writes.push(property);
  return originalDefineProperty.call(this, target, property, descriptor);
};
try {
  assert.deepEqual(read(), ['outside', 'Capture']);
} finally {
  Object.defineProperty = originalDefineProperty;
}
assert.deepEqual(writes, []);
