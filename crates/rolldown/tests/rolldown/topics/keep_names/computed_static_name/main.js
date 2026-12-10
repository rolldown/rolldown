import assert from 'node:assert';
import { entityKind } from './symbol.js';

// 'name' at runtime, but Rolldown does not know it. Rolldown always renames `Object` and
// `Promise`, so both classes get a `__name` call.
const key = ['na', 'me'].join('');

class Object {
  static [key]() {
    return 42;
  }
}
assert.strictEqual(Object.name(), 42);

// drizzle-orm uses an imported symbol in the same way: `static [entityKind] = '...'`.
var Promise = class {
  static [entityKind] = 'Promise';
};
assert.strictEqual(Promise.name, 'Promise');
