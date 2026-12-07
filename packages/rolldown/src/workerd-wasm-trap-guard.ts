/**
 * Guards every call from JavaScript into one wasm instance.
 *
 * An exception that leaves a wasm frame (a trap such as `unreachable` from a
 * Rust abort on out-of-memory or panic, an out-of-bounds access, a stack
 * overflow) stops wasm in the middle of its work. Its linear memory and Rust
 * state can be inconsistent from then on, so the instance must never run again.
 * emnapi calls into wasm from its own turns (threadsafe functions, async work,
 * finalizers, promise reactions), where no caller would see the error, so the
 * guard sits on the entry points themselves: the function table and the
 * exports.
 *
 * See internal-docs/workerd-managed-instance/implementation.md.
 */

export interface WasmTrap {
  /** What left the wasm frame, usually a `WebAssembly.RuntimeError`. */
  readonly error: unknown;
  /** The request size Rust's out-of-memory handler wrote to stderr, if it did. */
  readonly failedAllocationBytes: number | undefined;
  /** The linear-memory size when the instance trapped. */
  readonly memoryBytes: number;
}

export interface WasmTrapGuard {
  /** Set by the first trap; afterwards no guarded call enters wasm. */
  readonly trap: WasmTrap | undefined;
  /** Runs `listener` once, on the first trap, or now if it has happened. */
  onTrap(listener: (trap: WasmTrap) => void): void;
}

type WasmFunction = (...args: unknown[]) => unknown;

// What Rust's default allocation error handler prints before it aborts.
const OUT_OF_MEMORY_LINE = /memory allocation of (\d+) bytes failed/g;
const STDERR_TAIL_CHARS = 512;

class Guard implements WasmTrapGuard {
  trap: WasmTrap | undefined;
  memory: WebAssembly.Memory | undefined;
  #depth = 0;
  #listeners: Array<(trap: WasmTrap) => void> = [];
  #guarded = new WeakMap<WasmFunction, WasmFunction>();
  #stderrTail = '';
  #decoder: TextDecoder | undefined;

  onTrap(listener: (trap: WasmTrap) => void): void {
    if (this.trap === undefined) this.#listeners.push(listener);
    else listener(this.trap);
  }

  guardFunction(fn: WasmFunction): WasmFunction {
    let guarded = this.#guarded.get(fn);
    if (guarded === undefined) {
      guarded = (...args) => this.#call(fn, args);
      this.#guarded.set(fn, guarded);
    }
    return guarded;
  }

  #call(fn: WasmFunction, args: unknown[]): unknown {
    if (this.trap !== undefined) return undefined;
    this.#depth += 1;
    try {
      return fn(...args);
    } catch (error) {
      if (this.trap === undefined) this.#latch(error);
      // Rethrow toward the outermost guarded call, whose caller (an emnapi
      // turn, a timer, a plugin) gets `undefined`; the trap reaches the
      // listeners instead. A napi call in between can catch it (emnapi turns a
      // JS exception into a status), and then the outer wasm frame runs on
      // until it returns.
      if (this.#depth > 1) throw error;
      return undefined;
    } finally {
      this.#depth -= 1;
    }
  }

  #latch(error: unknown): void {
    let failedAllocationBytes: number | undefined;
    for (const match of this.#stderrTail.matchAll(OUT_OF_MEMORY_LINE)) {
      failedAllocationBytes = Number(match[1]);
    }
    const trap: WasmTrap = {
      error,
      failedAllocationBytes,
      memoryBytes: this.memory?.buffer.byteLength ?? 0,
    };
    this.trap = trap;
    for (const listener of this.#listeners.splice(0)) listener(trap);
  }

  recordStderr(iovs: number, iovsLength: number): void {
    const memory = this.memory;
    if (memory === undefined) return;
    this.#decoder ??= new TextDecoder();
    const view = new DataView(memory.buffer);
    let text = '';
    for (let i = 0; i < iovsLength; i++) {
      const pointer = view.getUint32(iovs + i * 8, true);
      const length = view.getUint32(iovs + i * 8 + 4, true);
      text += this.#decoder.decode(new Uint8Array(memory.buffer, pointer, length));
    }
    this.#stderrTail = (this.#stderrTail + text).slice(-STDERR_TAIL_CHARS);
  }
}

/** A table whose `get()` hands out guarded functions; everything else is the table's own. */
function guardTable(guard: Guard, table: WebAssembly.Table): WebAssembly.Table {
  const get = (index: number): unknown => {
    const entry: unknown = table.get(index);
    return typeof entry === 'function' ? guard.guardFunction(entry as WasmFunction) : entry;
  };
  return new Proxy(table, {
    get(target, property) {
      if (property === 'get') return get;
      const value: unknown = Reflect.get(target, property, target);
      return typeof value === 'function' ? value.bind(target) : value;
    },
  });
}

/** The instance as the loader sees it: every function export guarded. */
function guardInstance(guard: Guard, instance: WebAssembly.Instance): WebAssembly.Instance {
  const exports: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(instance.exports)) {
    exports[name] =
      typeof value === 'function' ? guard.guardFunction(value as WasmFunction) : value;
  }
  return { exports: Object.freeze(exports) } as WebAssembly.Instance;
}

/** Keep the memory for the trap report, and the tail of what the instance writes to fd 2. */
function guardImports(guard: Guard, importObject: WebAssembly.Imports): WebAssembly.Imports {
  const memory = importObject.env?.memory;
  if (memory instanceof WebAssembly.Memory) guard.memory = memory;
  const wasi = importObject.wasi_snapshot_preview1;
  const fdWrite = wasi?.fd_write;
  if (typeof fdWrite !== 'function') return importObject;
  return {
    ...importObject,
    wasi_snapshot_preview1: {
      ...wasi,
      fd_write: (fd: number, iovs: number, iovsLength: number, written: number): unknown => {
        if (fd === 2) {
          // An error here would unwind the wasm caller, which is a trap.
          try {
            guard.recordStderr(iovs, iovsLength);
          } catch {}
        }
        return fdWrite(fd, iovs, iovsLength, written);
      },
    },
  };
}

interface InstantiateSource {
  instance: WebAssembly.Instance;
  module: WebAssembly.Module;
}

/** The emnapi `instantiateNapiModule` options this guard extends. */
interface InstantiateOptions {
  getTable?: (exports: WebAssembly.Exports) => WebAssembly.Table;
  overwriteImports?: (importObject: WebAssembly.Imports) => WebAssembly.Imports | void;
  beforeInit?: (source: InstantiateSource) => void;
  [option: string]: unknown;
}

interface InstantiatedNapiModule extends InstantiateSource {
  napiModule: { exports: object };
}

type InstantiateNapiModule = (
  wasmInput: unknown,
  options: InstantiateOptions,
) => Promise<InstantiatedNapiModule>;

// Keyed by the addon exports, the object the deferred loader returns as `exports`.
const guards = new WeakMap<object, WasmTrapGuard>();

/** @internal The guard of the instance whose binding exports are `exports`, if it has one. */
export function wasmTrapGuardOf(exports: object): WasmTrapGuard | undefined {
  return guards.get(exports);
}

/**
 * @internal Wrap emnapi's `instantiateNapiModule` so each instance it creates
 * runs behind its own guard. Only emnapi's public options are used.
 */
export function guardInstantiateNapiModule(
  instantiate: InstantiateNapiModule,
): InstantiateNapiModule {
  return async (wasmInput, options) => {
    const guard = new Guard();
    const { getTable, overwriteImports, beforeInit } = options;
    const result = await instantiate(wasmInput, {
      ...options,
      getTable: (exports) =>
        guardTable(
          guard,
          getTable ? getTable(exports) : (exports.__indirect_function_table as WebAssembly.Table),
        ),
      overwriteImports: (importObject) => {
        const replaced = overwriteImports?.(importObject);
        return guardImports(
          guard,
          typeof replaced === 'object' && replaced !== null ? replaced : importObject,
        );
      },
      beforeInit:
        beforeInit &&
        ((source) => beforeInit({ ...source, instance: guardInstance(guard, source.instance) })),
    });
    // The guard swallowed a trap in the loader's registration calls.
    if (guard.trap !== undefined) throw guard.trap.error;
    guards.set(result.napiModule.exports, guard);
    return { ...result, instance: guardInstance(guard, result.instance) };
  };
}
