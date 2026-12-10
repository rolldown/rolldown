import assert from 'node:assert';

// Issue #12083 with a target without class static blocks/fields: the
// __name(...) call after the class must not replace a computed static
// `name` method either.
const key = 'name';
var Object = class {
  static [key]() {
    return 42;
  }
};
assert.strictEqual(Object.name(), 42);

class Iterable {
  static [Symbol.iterator]() {
    return 'iter';
  }
}
assert.strictEqual(Iterable.name, 'Iterable');
assert.strictEqual(Iterable[Symbol.iterator](), 'iter');

// Same for a computed static field, lowered to a defineProperty call.
class FieldMember {
  static [key] = 42;
}
assert.strictEqual(FieldMember.name, 42);

// `Symbol.for(...)` returns a Symbol, never the string `name`, so the class
// name is restored by the `__name(...)` call after the class.
class ForKey {
  static [Symbol.for('x')]() {
    return 'for';
  }
}
assert.strictEqual(ForKey.name, 'ForKey');
assert.strictEqual(ForKey[Symbol.for('x')](), 'for');
