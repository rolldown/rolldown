import { usedRules } from './lib.js';

const define = Object.defineProperty;
// The destructuring stays: for the analysis, a read of a property of a global can run a getter.
const { defineProperty } = Object;
const shared = { value: 'DEAD_shared_descriptor' };
const sharedMap = { x: { value: 'DEAD_shared_map' } };
function makeDescriptor() {
  return { value: 'DEAD_descriptor_result' };
}
function defineWith(descriptor) {
  Object.defineProperty({}, 'x', descriptor);
}

export function main() {
  Object.defineProperty({}, 'x', { value: 'DEAD_define_value' });
  Object.defineProperty({}, 'x', {
    get() {
      return 'DEAD_define_getter';
    },
    enumerable: true,
    configurable: true,
  });
  Object.defineProperty({}, 'x', { get: undefined, set: undefined });
  Object.defineProperty({}, 1, { value: 'DEAD_define_number_key', writable: true });
  Object.defineProperty({}, Symbol('DEAD_define_symbol_key'), { value: 1 });
  Object.defineProperty({ x: 1 }, 'x', { value: 'DEAD_define_redefine' });
  Object.defineProperties(
    {},
    {
      a: { value: 'DEAD_properties_value' },
      b: { get: () => 'DEAD_properties_getter' },
    },
  );
  Object.defineProperties({}, {});

  // Other new objects, keys, descriptors, and callees.
  Object.defineProperty([], 'x', { value: 'DEAD_define_array' });
  Object.defineProperty([], 0, { value: 'DEAD_define_array_index' });
  Object.defineProperty(function () {}, 'x', { value: 'DEAD_define_function' });
  Object.defineProperty(() => {}, 'name', { value: 'DEAD_define_arrow_name' });
  Object.defineProperty(class {}, 'x', { value: 'DEAD_define_class' });
  Object.defineProperty({}, 1n, { value: 'DEAD_define_bigint_key' });
  Object.defineProperty({}, { toString: () => 'x' }, { value: 'DEAD_define_object_key' });
  Object.defineProperty({}, 'x', { __proto__: null, value: 'DEAD_define_null_proto' });
  Object.defineProperty({}, 'x', { value: 'DEAD_define_symbol_field', [Symbol('ignored')]: 1 });
  Object.defineProperty({}, 'x', { get: 'DEAD_define_shadowed', get: undefined });
  Object.defineProperty({}, 'x', { get: Object });
  Object.defineProperties([], {
    x: { value: 'DEAD_properties_array' },
    [Symbol('DEAD_properties_symbol')]: { value: 1 },
  });
  Object.defineProperties({}, { __proto__: null, x: { value: 'DEAD_properties_null_proto' } });
  define({}, 'x', { value: 'DEAD_define_alias' });
  defineProperty({}, 'x', { value: 'DEAD_define_destructured' });
  Object.defineProperty({}, 'x', makeDescriptor());
  Object.defineProperty({}, 'x', shared);
  Object.defineProperty({}, 'y', shared);
  Object.defineProperties({}, sharedMap);
  Object.defineProperties([], sharedMap);
  defineWith({ value: 'DEAD_define_parameter' });
  return usedRules.length;
}
