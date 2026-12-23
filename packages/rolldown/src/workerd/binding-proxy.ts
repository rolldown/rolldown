// The workerd bundle aliases `src/binding.cjs` to this module (`aliasWorkerdPipelineModules` in
// `packages/rolldown/build.ts`), so the pipeline calls the binding of the instance that the
// running `withInstance()` entered, or else of the default instance. Evaluating this module has
// no side effects: each export looks the instance up per use.
//
// The binding exports are not listed here: while bundling, `aliasWorkerdPipelineModules` appends
// one `export const X = lazyExport('X')` per export of
// `src/emscripten-web/rolldown-binding.emscripten.mjs` that this module does not define itself.

type BindingExports = Record<string, unknown>;

export const NO_DEFAULT_INSTANCE: string =
  'There is no default workerd Rolldown instance outside workerd. ' +
  'Create an instance and run the call inside withInstance()';

let activeExports: BindingExports | undefined;
let defaultExports: BindingExports | Error = new Error(NO_DEFAULT_INSTANCE);

/** Route the pipeline's binding calls to `exports` until `exitBinding()`. */
export function enterBinding(exports: BindingExports): void {
  if (activeExports !== undefined && activeExports !== exports) {
    throw new Error(
      'Another workerd Rolldown instance is currently active in this module. ' +
        'Finish or close builds on it first',
    );
  }
  activeExports = exports;
}

export function exitBinding(): void {
  activeExports = undefined;
}

/** What calls outside `withInstance()` use: the default instance's exports, or why there are none. */
export function setDefaultBinding(exports: BindingExports | Error): void {
  defaultExports = exports;
}

function binding(name: string): any {
  const exports = activeExports ?? defaultExports;
  if (exports instanceof Error) throw exports;
  return exports[name];
}

// `rolldown/experimental` reads these for `memfs`, which only the WASI browser binding has.
export const __fs: undefined = undefined;
export const __volume: undefined = undefined;

// An instance keeps its async runtime until it is disposed: a build of an ended instance still
// reaches `close()`, and its release would stop the runtime of the instance in use by then.
export function startAsyncRuntime(): void {}
export function shutdownAsyncRuntime(): void {}

/**
 * A stand-in for binding export `name` that forwards every use to the active instance. One shape
 * serves functions, classes and enum objects: the `function` target makes both `apply` and
 * `construct` reachable. `prototype` is the target's own: `class extends` reads it while the bundle
 * loads, when there may be no instance yet, and the real one would keep its instance alive after
 * `dispose()`. `instanceof` asks the active instance's class instead.
 */
export function lazyExport(name: string): any {
  return new Proxy(function () {}, {
    apply: (_target, _thisArg, args) => Reflect.apply(binding(name), undefined, args),
    construct: (_target, args) => Reflect.construct(binding(name), args),
    get: (target, property) => {
      if (property === 'prototype') return target.prototype;
      if (property === Symbol.hasInstance)
        return (value: unknown) => value instanceof binding(name);
      return Reflect.get(binding(name), property);
    },
    has: (_target, property) => Reflect.has(binding(name), property),
  });
}
