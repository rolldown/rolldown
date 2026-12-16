// The workerd bundle aliases `src/binding.cjs` to this module (`aliasWorkerdPipelineModules` in
// `build.ts`), so the pipeline calls the binding of the instance that the running operation
// entered. Evaluating this module has no side effects: each export looks the instance up per use.
//
// The binding exports are not listed here: while bundling, `aliasWorkerdPipelineModules` appends
// one `export const X = lazyExport('X')` per export of
// `src/emscripten-web/rolldown-binding.emscripten.mjs`.

type BindingExports = Record<string, unknown>;

let activeExports: BindingExports | undefined;
let activeOperations = 0;
const enumObjects = new Map<string, object>();

/** Route the pipeline's binding calls to `exports` until the matching `exitBinding()`. */
export function enterBinding(exports: BindingExports): void {
  if (activeExports !== undefined && activeExports !== exports) {
    throw new Error(
      'Another workerd Rolldown instance is currently active in this module; ' +
        'finish or close builds on it first',
    );
  }
  activeExports = exports;
  activeOperations += 1;
}

export function exitBinding(): void {
  activeOperations -= 1;
  if (activeOperations === 0) activeExports = undefined;
}

function binding(name: string): any {
  const value = activeExports?.[name];
  if (value === undefined) {
    throw new Error(
      `Rolldown workerd binding '${name}' was used outside an active build; ` +
        `call build() with a live workerd Rolldown instance`,
    );
  }
  return value;
}

/**
 * A stand-in for binding export `name` that forwards every use to the active instance. One shape
 * serves functions, classes and enum objects: the `function` target makes both `apply` and
 * `construct` reachable, and its writable `prototype` lets the `get` trap return the real one, so
 * `instanceof` works while a build is active.
 */
export function lazyExport(name: string): any {
  const target = function () {};
  Object.defineProperty(target, 'name', { value: name });
  return new Proxy(target, {
    apply: (_target, _thisArg, args) => Reflect.apply(binding(name), undefined, args),
    construct: (_target, args) => Reflect.construct(binding(name), args),
    get: (target, property) => {
      let enumObject = enumObjects.get(name);
      if (enumObject === undefined) {
        // `name`, and `prototype` for `instanceof`, stay readable while no instance is active.
        if (activeExports === undefined && (property === 'name' || property === 'prototype')) {
          return Reflect.get(target, property);
        }
        const value = binding(name);
        if (typeof value !== 'object') return Reflect.get(value, property);
        // An enum object holds the same constants in every instance: keep the first one.
        enumObject = value as object;
        enumObjects.set(name, enumObject);
      }
      return Reflect.get(enumObject, property);
    },
    has: (_target, property) => Reflect.has(binding(name), property),
  });
}
