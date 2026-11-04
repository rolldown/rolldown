import { evalRead } from './eval.js';
import { exported, exportedByName } from './exported.js';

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
const pinned = { value: 2, writable: false, configurable: false };
attempt('LIVE_same_key_twice', () => {
  const held = {};
  Object.defineProperty(held, 'x', { value: 1 });
  Object.defineProperty(held, 'x', { value: 2 });
});
attempt('LIVE_same_key_in_properties', () => {
  const held = {};
  Object.defineProperty(held, 'x', { value: 1 });
  Object.defineProperties(held, { x: { value: 2 } });
});
// Only the last descriptor of a key that repeats defines the key, so `x` is not configurable.
attempt('LIVE_repeated_map_key', () => {
  const held = {};
  Object.defineProperties(held, { x: { value: 1, configurable: true }, x: { value: 2 } });
  Object.defineProperty(held, 'x', { value: 3 });
});
attempt('LIVE_after_freeze', () => {
  const held = {};
  Object.freeze(held);
  Object.defineProperty(held, 'x', { value: 1 });
});
attempt('LIVE_loop', () => {
  const held = {};
  Object.defineProperty(held, 'y', { value: 0 });
  for (let i = 0; i < 2; i++) {
    Object.defineProperty(held, 'x', { value: i });
  }
});
attempt('LIVE_key_not_literal', () => {
  const held = {};
  Object.defineProperty(held, 'x', { value: 1 });
  Object.defineProperty(held, String.fromCharCode(120), { value: 2 });
});
attempt('LIVE_invalid_descriptor', () => {
  const held = {};
  Object.defineProperty(held, 'x', { get: 1 });
  Object.defineProperty(held, 'y', { value: 1 });
});
attempt('LIVE_not_configurable_now', () => {
  const held = {};
  Object.defineProperty(held, 'x', { value: 1, configurable: true });
  Object.defineProperty(held, 'x', { value: 2, configurable: false });
  Object.defineProperty(held, 'x', { value: 3 });
});
attempt('LIVE_hidden_configurable', () => {
  const held = { x: 1 };
  Object.defineProperty(held, 'x', pinned);
  Object.defineProperty(held, 'x', { value: 3 });
});
attempt('LIVE_hidden_configurable_properties', () => {
  const held = { x: 1 };
  Object.defineProperties(held, { x: pinned });
  Object.defineProperties(held, { x: { value: 3 } });
});
attempt('LIVE_negative_zero', () => {
  const held = {};
  Object.defineProperty(held, 'x', { value: 0 });
  Object.defineProperty(held, 'x', { value: -0 });
});
attempt('LIVE_number_and_string_key', () => {
  const held = {};
  Object.defineProperty(held, 1, { value: 1 });
  Object.defineProperty(held, '1', { value: 2 });
});
attempt('LIVE_array_length', () => {
  const held = [];
  Object.defineProperty(held, 'x', { value: 1 });
  Object.defineProperty(held, 'length', { value: -1 });
});

// The definition runs code.
const descriptorProto = {};
Object.defineProperty(descriptorProto, 'x', {
  __proto__: {
    get value() {
      log('LIVE_descriptor_proto');
      return 1;
    },
  },
});
Object.defineProperty(descriptorProto, 'y', { value: 1 });
const descriptorGetter = {};
Object.defineProperty(descriptorGetter, 'x', {
  get value() {
    log('LIVE_descriptor_getter');
    return 1;
  },
});
Object.defineProperty(descriptorGetter, 'y', { value: 1 });

// Other code can see the object.
const read = {};
Object.defineProperty(read, 'x', { value: 'LIVE_read' });
Object.defineProperty(read, 'y', { value: 1 });
log(read.x);
const setter = {};
Object.defineProperty(setter, 'x', {
  set(value) {
    log(value);
  },
});
Object.defineProperty(setter, 'y', { value: 1 });
setter.x = 'LIVE_setter';
const closure = {};
Object.defineProperty(closure, 'x', {
  get() {
    return 'LIVE_closure';
  },
});
Object.defineProperty(closure, 'y', { value: 1 });
const readLater = () => closure.x;
log(readLater());
const usedResult = {};
const result = Object.defineProperty(usedResult, 'x', { value: 1 });
Object.defineProperty(usedResult, 'y', { value: 'LIVE_used_result' });
log(result.y);
log(exported.x);
log(exportedByName.x);
log(evalRead());

export const done = true;
