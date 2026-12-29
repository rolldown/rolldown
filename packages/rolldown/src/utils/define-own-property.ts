/**
 * Typed `Object.defineProperty` helpers for building JS wrappers with shared getter descriptors
 * and non-enumerable symbol state slots. Reusing one `JSFunction` and descriptor per property lets
 * V8 share accessor transitions across wrapper instances without per-instance closures.
 */

export interface OwnAccessorDescriptor<This, V> extends PropertyDescriptor {
  get: (this: This) => V;
  set?: (this: This, value: V) => void;
  enumerable: true;
  configurable: true;
}

export function ownGetter<This, V>(get: (this: This) => V): OwnAccessorDescriptor<This, V> {
  return { get, enumerable: true, configurable: true };
}

export function ownAccessor<This, V>(
  get: (this: This) => V,
  set: (this: This, value: V) => void,
): OwnAccessorDescriptor<This, V> {
  return { get, set, enumerable: true, configurable: true };
}

export function defineOwnHiddenValue<T extends object, K extends symbol, V>(
  obj: T,
  key: K,
  value: V,
): asserts obj is T & { readonly [P in K]: V } {
  Object.defineProperty(obj, key, {
    value,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

export function defineOwnValue<T extends object, K extends PropertyKey, V>(
  obj: T,
  key: K,
  value: V,
): asserts obj is T & Record<K, V> {
  Object.defineProperty(obj, key, {
    value,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

export function defineOwnAccessor<T extends object, K extends PropertyKey, V>(
  obj: T,
  key: K,
  descriptor: OwnAccessorDescriptor<T, V>,
): asserts obj is T & Record<K, V> {
  Object.defineProperty(obj, key, descriptor);
}
