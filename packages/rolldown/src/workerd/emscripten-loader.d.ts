// What `@rolldown/workerd` uses of the generated deferred Emscripten loader.
export interface EmscriptenInstance {
  readonly exports: Record<string, unknown>;
  /** Drain the instance's pending work and destroy its emnapi context. */
  dispose(): Promise<void>;
}

/** Create an independent instance; `moduleOverrides` are Emscripten `Module` options. */
export declare function createInstance(
  wasmSource: WebAssembly.Module,
  moduleOverrides?: Record<string, unknown>,
): Promise<EmscriptenInstance>;
