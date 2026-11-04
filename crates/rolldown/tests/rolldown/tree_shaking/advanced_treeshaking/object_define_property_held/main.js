// A freeze after the definitions.
const topLevel = { DEAD_top_level_init: 1 };
Object.defineProperty(topLevel, 'x', { value: 'DEAD_top_level_x' });
Object.defineProperty(topLevel, 'y', { value: 'DEAD_top_level_y' });
Object.freeze(topLevel);

export function main() {
  // Both methods, number keys, and a key that the literal already has.
  const mixed = { a: 'DEAD_mixed_init' };
  Object.defineProperty(mixed, 'a', { value: 'DEAD_mixed_a', enumerable: true });
  Object.defineProperty(mixed, 0, {
    get() {
      return 'DEAD_mixed_getter';
    },
  });
  Object.defineProperties(mixed, { b: { value: 'DEAD_mixed_b' }, 1: { set: undefined } });

  // The definitions go. The freeze stays: a literal in a function has no top-level holder, and
  // `Object.freeze` of such an object has an effect for the analysis.
  const frozen = {};
  Object.defineProperty(frozen, 'x', { value: 'DEAD_frozen_x' });
  Object.defineProperty(frozen, 'y', { value: 'DEAD_frozen_y' });
  Object.freeze(frozen);

  // A redefinition of a configurable property, and one that changes nothing.
  const redefined = {};
  Object.defineProperty(redefined, 'x', { value: 'DEAD_redefined_1', configurable: true });
  Object.defineProperty(redefined, 'x', { value: 'DEAD_redefined_2' });
  Object.defineProperty(redefined, 'x', { value: 'DEAD_redefined_3', writable: true });
  const same = {};
  Object.defineProperty(same, 'x', { value: 'DEAD_same', enumerable: true });
  Object.defineProperties(same, { x: { value: 'DEAD_same' } });
  const literalKey = { x: 'DEAD_literal_key' };
  Object.defineProperty(literalKey, 'x', { value: 1 });
  Object.defineProperty(literalKey, 'x', { get: undefined });

  // An array.
  const array = ['DEAD_array_init'];
  Object.defineProperty(array, 'x', { value: 'DEAD_array_x' });
  Object.defineProperties(array, { 0: { value: 'DEAD_array_0' } });

  // A `let` binding in a block.
  {
    let inner = {};
    Object.defineProperties(inner, { x: { value: 'DEAD_inner_x' } });
    Object.defineProperties(inner, { y: { value: 'DEAD_inner_y' } });
  }
  return 1;
}
