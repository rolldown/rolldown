import assert from 'node:assert';
import mixed from './mixed.json';

const data = require('./data.json');
assert.strictEqual(data.foo, 1);
const { nested } = require('./data.json');
assert.strictEqual(nested, data.nested);
assert.deepStrictEqual(nested, { value: 2 });
assert.strictEqual(data.__proto__, 'own');
assert.strictEqual(require('./array.json').length, 2);

// Other ways of observing the same object must keep the remaining keys.
assert.strictEqual(require('./mixed.json').foo, 1);
assert.strictEqual(mixed.other, 'mixed');
assert.strictEqual(require('./called.json').hasOwnProperty('other'), true);
assert.strictEqual(require('./escaped.json').foo, 1);
Object.defineProperty(Object.prototype, 'inherited', {
  configurable: true,
  get() {
    return this.other;
  },
});
assert.strictEqual(require('./inherited.json').inherited, 'inherited-value');
delete Object.prototype.inherited;

const late = await import('./late.js');
assert.strictEqual(late.value, 'late');
assert.deepStrictEqual(late.keys, ['foo', 'other']);
