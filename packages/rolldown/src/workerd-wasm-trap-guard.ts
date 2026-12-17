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

export class Guard {
  /** Set by the first trap. */
  trap: WasmTrap | undefined;
  /** The instance's linear memory, once it is instantiated. */
  memory: WebAssembly.Memory | undefined;
  /** Called on the first trap. A trap before it is set shows in `trap`. */
  onTrap: ((trap: WasmTrap) => void) | undefined;
  /** Set by the first trap or by `close()`; afterwards no guarded call enters wasm. */
  #closed = false;
  #depth = 0;
  #guarded = new WeakMap<WasmFunction, WasmFunction>();
  #stderrTail = '';

  /** Keep the tail of what the instance writes to stderr, for the trap report. */
  recordStderr(text: string): void {
    this.#stderrTail = (this.#stderrTail + text + '\n').slice(-STDERR_TAIL_CHARS);
  }

  /** Stop every later guarded call from entering wasm, as a trap does. */
  close(): void {
    this.#closed = true;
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
    if (this.#closed) return undefined;
    this.#depth += 1;
    try {
      return fn(...args);
    } catch (error) {
      if (this.trap === undefined) this.#latch(error);
      // Rethrow toward the outermost guarded call, whose caller (an emnapi
      // turn, a timer, a plugin) gets `undefined`; the trap reaches
      // `onTrap` instead. A napi call in between can catch it (emnapi turns a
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
    this.#closed = true;
    this.trap = trap;
    this.onTrap?.(trap);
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
  const pages = memory.buffer.byteLength / PAGE_BYTES;
  if (pages * PAGE_BYTES > maximumBytes) {
    throw new RangeError(
      `\`maximumMemoryPages\` is below the ${pages} pages the Wasm memory starts with`,
    );
  }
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
function guardInstance(
  guard: Guard,
  instance: WebAssembly.Instance,
  maximumBytes: number | undefined,
): WebAssembly.Instance {
  const exports: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(instance.exports)) {
    exports[name] =
      typeof value === 'function' ? guard.guardFunction(value as WasmFunction) : value;
  }
  // emcc minifies export names from `-O2` up; `crates/rolldown_binding/build.rs`
  // links at `-O1`. Fail here, as a trap or the memory cap would go unnoticed
  // without these two.
  const { memory, __indirect_function_table: table } = exports;
  if (!(memory instanceof WebAssembly.Memory) || !(table instanceof WebAssembly.Table)) {
    throw new Error(
      'The Rolldown Wasm module must export `memory` and `__indirect_function_table`',
    );
  }
  guard.memory = memory;
  if (maximumBytes !== undefined) capMemory(memory, maximumBytes);
  guardTable(guard, table);
  return { exports: Object.freeze(exports) } as WebAssembly.Instance;
}

/** The Emscripten module overrides that create one guarded instance. */
interface GuardedModule {
  guard: Guard;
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
        .then((instance) =>
          receiveInstance(guardInstance(guard, instance, maximumBytes), wasmModule),
        )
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
