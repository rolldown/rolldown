/**
 * Guards every call from JavaScript into one Emscripten wasm instance. A trap leaves its memory and
 * Rust state inconsistent, so the instance must never run again. emnapi and the hosted Tokio loop
 * call into wasm from their own turns, where no caller sees the error, so the guard sits on the
 * exports and the function table.
 * See internal-docs/workerd-managed-instance/implementation.md.
 */

export interface WasmTrap {
  /** What left the wasm frame, usually a `WebAssembly.RuntimeError`. */
  readonly error: unknown;
  /** Whether stderr shows the instance ran out of memory. */
  readonly outOfMemory: boolean;
  /** The request size Rust's out-of-memory handler wrote to stderr, if it did. */
  readonly failedAllocationBytes: number | undefined;
  readonly memoryBytes: number;
}

type WasmFunction = (...args: unknown[]) => unknown;

// What Rust's default allocation error handler prints before it aborts.
const OUT_OF_MEMORY_LINE = /memory allocation of (\d+) bytes failed/;
// The panic message of an allocator that cannot grow, such as oxc's arena.
const OUT_OF_MEMORY_PANIC = /^out of memory$/m;
const STDERR_TAIL_CHARS = 512;
const PAGE_BYTES = 65536;

export class Guard {
  trap: WasmTrap | undefined;
  memory: WebAssembly.Memory | undefined;
  /** Called on the first trap. A trap before it is set shows in `trap`. */
  onTrap: ((trap: WasmTrap) => void) | undefined;
  /** Set by the first trap or by `close()`; afterwards no guarded call enters wasm. */
  #closed = false;
  #depth = 0;
  #guarded = new WeakMap<WasmFunction, WasmFunction>();
  #stderrTail = '';

  recordStderr(text: string): void {
    this.#stderrTail = (this.#stderrTail + text + '\n').slice(-STDERR_TAIL_CHARS);
  }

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
    const failedAllocation = OUT_OF_MEMORY_LINE.exec(this.#stderrTail);
    const failedAllocationBytes = failedAllocation ? Number(failedAllocation[1]) : undefined;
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

/** An own `get()` on the table itself: a Proxy would not pass for a `WebAssembly.Table`. */
function guardTable(guard: Guard, table: WebAssembly.Table): void {
  const get = table.get.bind(table);
  Object.defineProperty(table, 'get', {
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
    value: (delta: number): number => {
      if (memory.buffer.byteLength + delta * PAGE_BYTES > maximumBytes) {
        throw new RangeError(`The Wasm memory cannot grow past ${maximumBytes} bytes`);
      }
      return grow(delta);
    },
  });
}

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

/**
 * workerd forbids random bytes at module scope, where Rust's hash maps may read their seed.
 * `Math.random()` works there and is enough for a seed.
 */
function withRandomFallback(guard: Guard, imports: WebAssembly.Imports): WebAssembly.Imports {
  const wasi = imports.wasi_snapshot_preview1;
  const randomGet = wasi.random_get as (pointer: number, size: number) => number;
  return {
    ...imports,
    wasi_snapshot_preview1: {
      ...wasi,
      random_get(pointer: number, size: number): number {
        try {
          return randomGet(pointer, size);
        } catch {
          const bytes = new Uint8Array(guard.memory!.buffer, pointer, size);
          for (let i = 0; i < size; i++) bytes[i] = Math.random() * 256;
          return 0;
        }
      },
    },
  };
}

/** @internal Uses only Emscripten's public `Module` options. */
export function guardedModule(
  wasmModule: WebAssembly.Module,
  maximumBytes: number | undefined,
): { guard: Guard; overrides: Record<string, unknown> } {
  const guard = new Guard();
  const overrides = {
    // The napi-rs loader fails `createInstance` when this rejects.
    instantiateWasm(
      imports: WebAssembly.Imports,
      receiveInstance: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ): Promise<void> {
      return WebAssembly.instantiate(wasmModule, withRandomFallback(guard, imports)).then(
        (instance) => {
          receiveInstance(guardInstance(guard, instance, maximumBytes), wasmModule);
        },
      );
    },
    printErr(text: string): void {
      guard.recordStderr(text);
      console.error(text);
    },
  };
  return { guard, overrides };
}
