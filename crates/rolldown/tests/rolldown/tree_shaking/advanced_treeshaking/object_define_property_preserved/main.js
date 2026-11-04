globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The alias hides the callback from the `try` rule, so the walk of the callback checks it.
const attempt = (name, run) => {
  const call = run;
  try {
    call();
  } catch {
    log(name);
  }
};

// The definition throws.
attempt('LIVE_getter_not_callable', () => {
  Object.defineProperty({}, 'x', { get: 1 });
});
attempt('LIVE_accessor_and_value', () => {
  Object.defineProperty({}, 'x', { get() {}, value: 1 });
});
attempt('LIVE_accessor_and_writable', () => {
  Object.defineProperty({}, 'x', { set: undefined, writable: true });
});
attempt('LIVE_missing_descriptor', () => {
  Object.defineProperty({}, 'x');
});
attempt('LIVE_descriptor_not_object', () => {
  Object.defineProperty({}, 'x', 1);
});
attempt('LIVE_target_not_object', () => {
  Object.defineProperty(1, 'x', { value: 1 });
});
attempt('LIVE_frozen_target', () => {
  Object.defineProperty(Object.freeze({}), 'x', { value: 1 });
});
attempt('LIVE_array_length', () => {
  Object.defineProperty([], 'length', { value: -1 });
});
attempt('LIVE_function_prototype', () => {
  Object.defineProperty(function () {}, 'prototype', { get() {} });
});
attempt('LIVE_spread_descriptor', () => {
  Object.defineProperty({}, 'x', { ...{ get: 1 } });
});
attempt('LIVE_properties_not_object', () => {
  Object.defineProperties({}, { x: 1 });
});
attempt('LIVE_properties_getter_not_callable', () => {
  Object.defineProperties({}, { x: { get: 'no' } });
});
attempt('LIVE_class_prototype', () => {
  Object.defineProperty(class {}, 'prototype', { value: 1 });
});
attempt('LIVE_opaque_class', () => {
  Object.defineProperty(
    class {
      static {
        Object.freeze(this);
      }
    },
    'x',
    { value: 1 },
  );
});
attempt('LIVE_array_object_key', () => {
  Object.defineProperty([], { toString: () => 'length' }, { value: -1 });
});
attempt('LIVE_properties_array_length', () => {
  Object.defineProperties([], { length: { value: -1 } });
});
const written = { value: 1 };
written.get = function () {};
attempt('LIVE_descriptor_written', () => {
  Object.defineProperty({}, 'x', written);
});
const escaped = { value: 1 };
Object.assign(escaped, { get() {} });
attempt('LIVE_descriptor_escaped', () => {
  Object.defineProperty({}, 'x', escaped);
});
const writtenMap = { x: { value: 1 } };
writtenMap.y = { get: 1 };
attempt('LIVE_map_written', () => {
  Object.defineProperties({}, writtenMap);
});
attempt('LIVE_alias_in_tdz', () => {
  defineInTdz({}, 'x', { value: 1 });
});
const defineInTdz = Object.defineProperty;
attempt('LIVE_alias_before_init', () => {
  defineBeforeInit({}, 'x', { value: 1 });
});
var defineBeforeInit = Object.defineProperty;

// The definition runs code.
Object.defineProperty({}, 'x', {
  get value() {
    log('LIVE_descriptor_getter');
    return 1;
  },
});
Object.defineProperty({}, 'x', {
  __proto__: {
    get value() {
      log('LIVE_descriptor_proto');
      return 1;
    },
  },
});
Object.defineProperty(
  {},
  {
    toString() {
      log('LIVE_key_conversion');
      return 'x';
    },
  },
  { value: 1 },
);
Object.defineProperties(
  {},
  {
    get x() {
      log('LIVE_properties_getter');
      return { value: 1 };
    },
  },
);
let defineLater = Object.defineProperty;
defineLater = () => log('LIVE_alias_reassigned');
defineLater({}, 'x', { value: 1 });

// Code reads the defined property.
const held = {};
Object.defineProperty(held, 'x', { value: 'LIVE_held' });
log(held.x);
const used = Object.defineProperty({}, 'x', { value: 'LIVE_used' });
log(used.x);
const usedMany = Object.defineProperties({}, { x: { value: 'LIVE_used_many' } });
log(usedMany.x);

export const done = true;
