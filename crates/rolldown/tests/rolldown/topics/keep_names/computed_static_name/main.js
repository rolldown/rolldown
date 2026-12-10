import assert from 'node:assert';

// Issue #12083: `key` evaluates to 'name', so the computed static method
// IS the class's `name` member. The inserted `__name` static block must
// not replace it with a string.
const key = 'name';
var Object = class {
  static [key]() {
    return 42;
  }
};
assert.strictEqual(Object.name(), 42);

// Same for a class declaration whose computed key is a variable.
class Declared {
  static [key]() {
    return 43;
  }
}
assert.strictEqual(Declared.name(), 43);

// A computed key that provably cannot be 'name' (a Symbol) must not
// suppress restoring the class name.
class Iterable {
  static [Symbol.iterator]() {
    return 'iter';
  }
  static make() {
    return Iterable;
  }
}
assert.strictEqual(Iterable.name, 'Iterable');
assert.strictEqual(Iterable[Symbol.iterator](), 'iter');

// A literal computed key other than 'name' also keeps the restored name.
class OtherKey {
  static ['other']() {
    return 'other';
  }
}
assert.strictEqual(OtherKey.name, 'OtherKey');
assert.strictEqual(OtherKey.other(), 'other');

// Computed static fields and accessors whose key is `name` are the class's
// `name` member too, so they must not be replaced either.
class FieldMember {
  static [key] = 42;
}
assert.strictEqual(FieldMember.name, 42);

class GetterMember {
  static get [key]() {
    return 43;
  }
}
assert.strictEqual(GetterMember.name, 43);

// A shadowed `Symbol` is not the global: `Symbol.iterator` here IS `name`.
function shadowedSymbol() {
  const Symbol = { iterator: 'name' };
  class Shadowed {
    static [Symbol.iterator]() {
      return 44;
    }
  }
  assert.strictEqual(Shadowed.name(), 44);
}
shadowedSymbol();

// A private `#name` is not the public `name` member, so the class name is kept.
class PrivateName {
  static #name() {
    return 45;
  }
  static make() {
    return PrivateName.name;
  }
}
assert.strictEqual(PrivateName.make(), 'PrivateName');
