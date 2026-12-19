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
 * `instanceof` works.
 */
export function lazyExport(name: string): any {
  return new Proxy(function () {}, {
    apply: (_target, _thisArg, args) => Reflect.apply(binding(name), undefined, args),
    construct: (_target, args) => Reflect.construct(binding(name), args),
    get: (_target, property) => Reflect.get(binding(name), property),
    has: (_target, property) => Reflect.has(binding(name), property),
  });
}
