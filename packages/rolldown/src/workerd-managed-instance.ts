/**
 * The instance handle `@rolldown/workerd` exposes.
 *
 * The `@napi-rs/cli` deferred Emscripten loader owns everything below the
 * N-API boundary: a fresh Emscripten module and emnapi context per instance,
 * and a `dispose()` that drains pending work. This layer adds what the loader
 * cannot know: which operations are using the instance, and that a trap in its
 * wasm code broke it.
 *
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
import {
  createInstance as createDeferredInstance,
  type EmscriptenInstance,
} from './workerd-emscripten-loader.js';
import { enterBinding, exitBinding } from './workerd-binding-proxy';
import { type Guard, guardedModule, type WasmTrap } from './workerd-wasm-trap-guard';

/** The compiled Rolldown Wasm module (`@rolldown/workerd/rolldown.wasm`), its bytes, or a promise for either. */
export type WorkerdModuleInput =
  | WebAssembly.Module
  | BufferSource
  | PromiseLike<WebAssembly.Module | BufferSource>;

export interface WorkerdInstanceOptions {
  /**
   * The most 64 KiB pages the instance's linear memory may grow to. Past it, a
   * build fails as if the memory were full, and the instance breaks. Set it
   * below your platform's memory limit. Omitted, only the module's own maximum
   * applies.
   */
  maximumMemoryPages?: number;
}

/** One independent workerd Rolldown instance. */
export interface WorkerdRolldownInstance {
  /** Current linear-memory size; 0 once `dispose()` has completed. */
  readonly memoryBytes: number;
  readonly disposed: boolean;
  /**
   * Whether the instance's Wasm code trapped, for example because it ran out
   * of memory. A broken instance is never used again: the builds running on it
   * and every later call reject with the error of the trap. Dispose it and
   * create a new instance.
   */
  readonly broken: boolean;
  /**
   * Destroy this instance's N-API environment. Builds still running on it
   * reject. If cleanup fails, the instance is still disposed and the promise
   * rejects with the error.
   */
  dispose(): Promise<void>;
}

const DISPOSED = 'This workerd Rolldown instance has been disposed';
const DISPOSING = 'This workerd Rolldown instance is unavailable because disposal has started';
const PAGE_BYTES = 65536;
const MIB = 1024 * 1024;

interface InstanceState {
  // Dropped once disposal completes, so a retained handle keeps neither the
  // exports nor the linear memory (`guard.memory`) alive.
  loader: EmscriptenInstance | undefined;
  guard: Guard | undefined;
  /** Rejects the result of each `build()`, `transform()` or `minify()` call using the instance. */
  operations: Set<(error: Error) => void>;
  broken: Error | undefined;
  /** Set when disposal starts; no operation can start after that. */
  disposing: Promise<void> | undefined;
}

// Only this module can count operations; the public handle carries no counter.
const states = new WeakMap<WorkerdRolldownInstance, InstanceState>();

function stateOf(instance: WorkerdRolldownInstance | undefined): InstanceState {
  const state = instance === undefined ? undefined : states.get(instance);
  if (state === undefined) {
    throw new TypeError(
      'Expected a workerd Rolldown instance created by createInstance(); ' +
        'pass it as the `instance` option',
    );
  }
  return state;
}

function usableLoader(state: InstanceState): EmscriptenInstance {
  if (state.loader === undefined) throw new Error(DISPOSED);
  if (state.broken !== undefined) throw state.broken;
  if (state.disposing !== undefined) throw new Error(DISPOSING);
  return state.loader;
}

/** Release what an operation holds; a no-op once released. */
function endOperation(state: InstanceState, fail: (error: Error) => void): void {
  if (state.operations.delete(fail)) exitBinding();
}

/**
 * @internal Run `run` as one operation on `instance`: refuse a disposed or
 * broken instance, make it the active binding of this module copy, and hold it
 * until the result settles. If the instance traps meanwhile, the result
 * rejects with the trap's error. `run` starts synchronously, so a `dispose()`
 * made right after this call already sees the operation and fails it.
 *
 * `run` gets `throwIfEnded`, which throws once `dispose()` or a trap has failed
 * the operation. Its code keeps running after that, and its binding calls then
 * reach whichever instance is active.
 */
export function runOperation<T>(
  instance: WorkerdRolldownInstance | undefined,
  run: (throwIfEnded: () => void) => T | Promise<T>,
): Promise<T> {
  const state = stateOf(instance);
  // Throws while another instance is the active binding.
  enterBinding(usableLoader(state).exports);
  let fail!: (error: Error) => void;
  const result = new Promise<T>((resolve, reject) => {
    // A trap inside `run` breaks the instance, and so rejects this, before
    // `run` returns.
    fail = reject;
    state.operations.add(fail);
    const settleError = (error: unknown) => reject(state.broken ?? releaseFrames(error));
    const throwIfEnded = () => {
      if (!state.operations.has(fail)) throw state.broken ?? new Error(DISPOSING);
    };
    try {
      Promise.resolve(run(throwIfEnded)).then(resolve, settleError);
    } catch (error) {
      settleError(error);
    }
  });
  return result.finally(() => endOperation(state, fail));
}

/**
 * Reading a stack formats it. Until then V8 keeps its frames, which reach the
 * instance's memory, alive with the error.
 */
function releaseFrames<T>(error: T): T {
  if (error instanceof Error) {
    Reflect.get(error, 'stack');
    if (error.cause instanceof Error) Reflect.get(error.cause, 'stack');
  }
  return error;
}

function mib(bytes: number): string {
  return `${Number((bytes / MIB).toFixed(1))} MiB`;
}

function trapError(trap: WasmTrap, maximumBytes: number | undefined): Error {
  const limit = maximumBytes === undefined ? '' : ` (maximum ${mib(maximumBytes)})`;
  const memory = `${mib(trap.memoryBytes)} of Wasm memory in use${limit}`;
  const cause = trap.error;
  const what = !trap.outOfMemory
    ? `crashed (${cause instanceof Error ? `${cause.name}: ${cause.message}` : String(cause)}) with ${memory}`
    : trap.failedAllocationBytes === undefined
      ? `ran out of memory with ${memory}`
      : `ran out of memory: allocating ${trap.failedAllocationBytes} bytes failed with ${memory}`;
  return releaseFrames(
    new Error(
      `The workerd Rolldown instance ${what}. It cannot be used again: ` +
        'dispose() it and create a new instance.',
      { cause },
    ),
  );
}

async function compiledModule(input: WorkerdModuleInput): Promise<WebAssembly.Module> {
  const source = await input;
  return source instanceof WebAssembly.Module ? source : WebAssembly.compile(source);
}

/**
 * Create one independent instance with its own linear memory. Only one
 * instance can run builds at a time, so create one at module scope and pass it
 * to every call. Disposal is asynchronous and idempotent once it has completed.
 */
export async function createInstance(
  wasmInput: WorkerdModuleInput,
  options?: WorkerdInstanceOptions,
): Promise<WorkerdRolldownInstance> {
  const maximumPages = options?.maximumMemoryPages;
  if (maximumPages !== undefined && !(Number.isInteger(maximumPages) && maximumPages > 0)) {
    throw new TypeError('`maximumMemoryPages` must be a positive integer');
  }
  const maximumBytes = maximumPages === undefined ? undefined : maximumPages * PAGE_BYTES;
  const wasmModule = await compiledModule(wasmInput);
  const { guard, overrides } = guardedModule(wasmModule, maximumBytes);
  const loader = await createDeferredInstance(wasmModule, overrides);
  // The guard swallowed a trap in the loader's registration calls.
  if (guard.trap !== undefined) {
    await loader.dispose().catch(() => {});
    throw guard.trap.error;
  }
  const state: InstanceState = {
    loader,
    guard,
    operations: new Set(),
    broken: undefined,
    disposing: undefined,
  };
  const instance: WorkerdRolldownInstance = Object.freeze({
    get memoryBytes(): number {
      return state.guard?.memory?.buffer.byteLength ?? 0;
    },
    get disposed(): boolean {
      return state.loader === undefined;
    },
    get broken(): boolean {
      return state.broken !== undefined;
    },
    dispose(): Promise<void> {
      const { loader, guard } = state;
      if (loader === undefined || guard === undefined) return Promise.resolve();
      if (state.disposing !== undefined) return state.disposing;
      if (state.operations.size > 0) {
        // A build can wait forever, for example on a hook of a request that
        // workerd cancelled, so disposal fails it instead of waiting. Its wasm
        // work stops where it is, as after a trap.
        guard.close();
        const error = new Error(DISPOSING);
        for (const fail of state.operations) {
          fail(error);
          endOperation(state, fail);
        }
      }
      // Set before the loader tears the environment down, so no new build can
      // enter a half-destroyed instance. The loader destroys the emnapi context
      // even when draining fails, so the instance is gone either way.
      state.disposing = Promise.resolve()
        .then(() => loader.dispose())
        .finally(() => {
          // Objects kept from a build must not enter the disposed wasm.
          guard.close();
          state.loader = undefined;
          state.guard = undefined;
        });
      return state.disposing;
    },
  });
  states.set(instance, state);
  guard.onTrap = (trap) => {
    const error = trapError(trap, maximumBytes);
    state.broken = error;
    // Release the binding here too: the `finally` in `runOperation` never runs
    // for an operation whose request workerd already ended.
    for (const fail of state.operations) {
      fail(error);
      endOperation(state, fail);
    }
  };
  return instance;
}
