/**
 * Guards every call from JavaScript into one Emscripten wasm instance.
 *
 * An exception that leaves a wasm frame (a trap such as `unreachable` from a
 * Rust abort on out-of-memory or panic, an out-of-bounds access, a stack
 * overflow) stops wasm in the middle of its work. Its linear memory and Rust
 * state can be inconsistent from then on, so the instance must never run again.
 * emnapi and the hosted Tokio loop call into wasm from their own turns
 * (immediates, timers, finalizers), where no caller would see the error, so the
 * guard sits on the entry points themselves: the function table and the
 * exports.
 *
 * See internal-docs/workerd-managed-instance/implementation.md.
 */

export interface WasmTrap {
  /** What left the wasm frame, usually a `WebAssembly.RuntimeError`. */
  readonly error: unknown;
  /** Whether stderr shows the instance ran out of memory. */
  readonly outOfMemory: boolean;
  /** The request size Rust's out-of-memory handler wrote to stderr, if it did. */
  readonly failedAllocationBytes: number | undefined;
  /** The linear-memory size when the instance trapped. */
  readonly memoryBytes: number;
}

type WasmFunction = (...args: unknown[]) => unknown;

// What Rust's default allocation error handler prints before it aborts.
const OUT_OF_MEMORY_LINE = /memory allocation of (\d+) bytes failed/g;
// The panic message of an allocator that cannot grow, such as oxc's arena.
const OUT_OF_MEMORY_PANIC = /^out of memory$/m;
const STDERR_TAIL_CHARS = 512;
const PAGE_BYTES = 65536;

class Guard {
  trap: WasmTrap | undefined;
  memory: WebAssembly.Memory | undefined;
  #depth = 0;
  #listeners: Array<(trap: WasmTrap) => void> = [];
  #guarded = new WeakMap<WasmFunction, WasmFunction>();
  #stderrTail = '';

  onTrap(listener: (trap: WasmTrap) => void): void {
    if (this.trap === undefined) this.#listeners.push(listener);
    else listener(this.trap);
  }

  /** Keep the tail of what the instance writes to stderr, for the trap report. */
  recordStderr(text: string): void {
    this.#stderrTail = (this.#stderrTail + text + '\n').slice(-STDERR_TAIL_CHARS);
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
      outOfMemory:
        failedAllocationBytes !== undefined || OUT_OF_MEMORY_PANIC.test(this.#stderrTail),
      failedAllocationBytes,
      memoryBytes: this.memory?.buffer.byteLength ?? 0,
    };
    this.trap = trap;
    for (const listener of this.#listeners.splice(0)) listener(trap);
  }
}

/**
 * The instance's own table, with an own `get()` that hands out guarded functions.
 * A Proxy would not pass for a `WebAssembly.Table`.
 */
function guardTable(guard: Guard, table: WebAssembly.Table): void {
  const get = table.get.bind(table);
  Object.defineProperty(table, 'get', {
    configurable: true,
    value: (index: number): unknown => {
      const entry: unknown = get(index);
      return typeof entry === 'function' ? guard.guardFunction(entry as WasmFunction) : entry;
    },
  });
}

/**
 * Emscripten grows the memory through `wasmMemory.grow()` and treats a throw as
 * a full memory, so past `maximumBytes` an allocation fails as it would at the
 * module's own maximum.
 */
function capMemory(memory: WebAssembly.Memory, maximumBytes: number): void {
  const grow = memory.grow.bind(memory);
  Object.defineProperty(memory, 'grow', {
    configurable: true,
    value: (delta: number): number => {
      if (memory.buffer.byteLength + delta * PAGE_BYTES > maximumBytes) {
        throw new RangeError(`The Wasm memory cannot grow past ${maximumBytes} bytes`);
      }
      return grow(delta);
    },
  });
}

/** The instance as the glue sees it: every function export guarded. */
function guardInstance(guard: Guard, instance: WebAssembly.Instance): WebAssembly.Instance {
  const exports: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(instance.exports)) {
    exports[name] =
      typeof value === 'function' ? guard.guardFunction(value as WasmFunction) : value;
  }
  const memory = exports.memory;
  if (memory instanceof WebAssembly.Memory) guard.memory = memory;
  const table = exports.__indirect_function_table;
  if (table instanceof WebAssembly.Table) guardTable(guard, table);
  return { exports: Object.freeze(exports) } as WebAssembly.Instance;
}

/** The Emscripten module overrides that create one guarded instance. */
export interface GuardedModule {
  guard: {
    /** Set by the first trap; afterwards no guarded call enters wasm. */
    readonly trap: WasmTrap | undefined;
    /** The instance's linear memory, once it is instantiated. */
    readonly memory: WebAssembly.Memory | undefined;
    /** Runs `listener` once, on the first trap, or now if it has happened. */
    onTrap(listener: (trap: WasmTrap) => void): void;
  };
  overrides: Record<string, unknown>;
  /** Rejects if instantiating the module fails. */
  failed: Promise<never>;
}

/**
 * @internal Emscripten module overrides that instantiate `wasmModule` behind a
 * new guard, with its memory capped at `maximumBytes` when given. Only
 * Emscripten's public `Module` options are used.
 */
export function guardedModule(
  wasmModule: WebAssembly.Module,
  maximumBytes: number | undefined,
): GuardedModule {
  const guard = new Guard();
  let fail: (error: unknown) => void = () => {};
  const failed = new Promise<never>((_, reject) => {
    fail = reject;
  });
  // Unhandled only if nobody races it, which createInstance always does.
  failed.catch(() => {});
  const overrides = {
    instantiateWasm(
      imports: WebAssembly.Imports,
      receiveInstance: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ): object {
      WebAssembly.instantiate(wasmModule, imports)
        .then((instance) => {
          const guarded = guardInstance(guard, instance);
          if (maximumBytes !== undefined && guard.memory !== undefined) {
            capMemory(guard.memory, maximumBytes);
          }
          receiveInstance(guarded, wasmModule);
        })
        .catch(fail);
      return {};
    },
    printErr(text: string): void {
      guard.recordStderr(text);
      console.error(text);
    },
  };
  return { guard, overrides, failed };
}
