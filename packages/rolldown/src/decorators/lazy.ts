import {
  getOrCreateOwnLazyFields,
  LAZY_CACHE_KEY,
  type PlainObjectLike,
} from '../types/plain-object-like';

/**
 * Decorator that marks a getter as lazy-evaluated and cached.
 *
 * **What "lazy" means here:**
 * 1. Data is lazily fetched from Rust bindings only when the property is accessed (not eagerly on construction)
 * 2. Once fetched, the data is cached for subsequent accesses (performance optimization)
 * 3. Despite being a getter, it behaves like a plain object property (enumerable, appears in Object.keys())
 *
 * **Important**: Properties decorated with `@lazyProp` are defined as own enumerable
 * properties on each instance (not on the prototype). This ensures they:
 * - Appear in Object.keys() and Object.getOwnPropertyNames()
 * - Are included in object spreads ({...obj})
 * - Are enumerable in for...in loops
 *
 * Classes using this decorator must extend `PlainObjectLike` base class.
 *
 * @example
 * ```typescript
 * class MyClass extends PlainObjectLike {
 *   @lazyProp
 *   get expensiveValue() {
 *     return someExpensiveComputation();
 *   }
 * }
 * ```
 */
export function lazyProp<T>(
  target: PlainObjectLike,
  propertyKey: string,
  descriptor: TypedPropertyDescriptor<T>,
): TypedPropertyDescriptor<T> {
  const originalGetter = descriptor.get;
  if (!originalGetter) {
    return descriptor;
  }

  // Create one shared caching descriptor per `(Class, propertyKey)` at decoration time so every
  // instance reuses the same `JSFunction` and V8 accessor transition.
  getOrCreateOwnLazyFields(target.constructor).set(propertyKey, {
    get(this: { [LAZY_CACHE_KEY]?: Record<string, unknown> }): unknown {
      const cache = this[LAZY_CACHE_KEY];
      if (cache !== undefined && Object.hasOwn(cache, propertyKey)) {
        return cache[propertyKey];
      }
      const value: T = originalGetter.call(this);
      if (cache !== undefined) {
        cache[propertyKey] = value;
      }
      return value;
    },
    enumerable: true,
    configurable: true,
  });

  // Return a non-enumerable descriptor for the prototype
  // This ensures the property won't show up when enumerating the prototype,
  // and will be shadowed by the own property defined in setupLazyProperties()
  return {
    enumerable: false,
    configurable: true,
  };
}
