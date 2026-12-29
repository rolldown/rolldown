import { defineOwnHiddenValue } from '../utils/define-own-property';

const LAZY_CACHE_KEY: unique symbol = Symbol('__lazy_cache__');

export interface LazyCacheCarrier {
  [LAZY_CACHE_KEY]?: Record<string, unknown>;
}

const lazyFieldsRegistry = new WeakMap<Function, Map<string, PropertyDescriptor>>();

function lookupLazyFields(ctor: object | null): Map<string, PropertyDescriptor> | undefined {
  let cur: object | null = ctor;
  while (typeof cur === 'function') {
    const found = lazyFieldsRegistry.get(cur);
    if (found) return found;
    cur = Reflect.getPrototypeOf(cur);
  }
  return undefined;
}

/**
 * @internal
 */
export function getOrCreateOwnLazyFields(ctor: Function): Map<string, PropertyDescriptor> {
  let fields = lazyFieldsRegistry.get(ctor);
  if (!fields) {
    fields = new Map<string, PropertyDescriptor>(lookupLazyFields(Reflect.getPrototypeOf(ctor)));
    lazyFieldsRegistry.set(ctor, fields);
  }
  return fields;
}

/**
 * Base class for classes that use `@lazyProp` decorated properties.
 *
 * **Design Pattern in Rolldown:**
 * This is a common pattern in Rolldown due to its three-layer architecture:
 * TypeScript API → NAPI Bindings → Rust Core
 *
 * **Why we use getters:**
 * For performance - to lazily fetch data from Rust bindings only when needed,
 * rather than eagerly fetching all data during object construction.
 *
 * **The problem:**
 * Getters defined on class prototypes are non-enumerable by default, which breaks:
 * - Object spread operators ({...obj})
 * - Object.keys() and similar methods
 * - Standard JavaScript object semantics
 *
 * **The solution:**
 * This base class automatically converts `@lazyProp` decorated getters into
 * own enumerable getters on each instance during construction.
 *
 * **Result:**
 * Objects get both lazy-loading performance benefits AND plain JavaScript object behavior.
 *
 * @example
 * ```typescript
 * class MyClass extends PlainObjectLike {
 *   @lazyProp
 *   get myProp() {
 *     return fetchFromRustBinding();
 *   }
 * }
 * ```
 */
export class PlainObjectLike {
  constructor() {
    setupLazyProperties(this);
  }
}

/**
 * Set up lazy properties as own getters on an instance.
 * This is called automatically by the `PlainObjectLike` base class constructor.
 *
 * @param instance - The instance to set up lazy properties on
 * @internal
 */
function setupLazyProperties(instance: PlainObjectLike): void {
  const lazyFields = lookupLazyFields(instance.constructor);
  if (!lazyFields) return;

  // Allocate the backing cache object upfront so `Object.freeze(instance)` before the first read
  // still permits lazy population, and re-entrant sibling `@lazyProp` getters share one cache.
  const cache: Record<string, unknown> = {};
  defineOwnHiddenValue(instance, LAZY_CACHE_KEY, cache);

  // Reuse the per-(Class, propertyKey) shared descriptor created by `@lazyProp` so V8 reuses
  // accessor transitions across instances instead of allocating per-instance closures.
  for (const [propertyKey, descriptor] of lazyFields) {
    Object.defineProperty(instance, propertyKey, descriptor);
  }
}

/**
 * Get all lazy field names from a class instance.
 *
 * @param instance - Instance to inspect
 * @returns Set of lazy property names
 */
export function getLazyFields(instance: PlainObjectLike): Set<string> {
  const lazyFields = lookupLazyFields(instance.constructor);
  return lazyFields ? new Set(lazyFields.keys()) : new Set();
}

/**
 * @internal
 * Export the symbol for use by the lazyProp decorator
 */
export { LAZY_CACHE_KEY };
