/**
 * The instance handle of `@rolldown/workerd`. It adds what the `@napi-rs/cli` loader cannot know:
 * which operations use the instance, and that a trap broke it.
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
import {
  createInstance as createDeferredInstance,
  type EmscriptenInstance,
} from './workerd-emscripten-loader.js';
import { enterBinding, exitBinding } from './workerd-binding-proxy';
import { type Guard, guardedModule, type WasmTrap } from './workerd-wasm-trap-guard';

export interface WorkerdInstanceOptions {
  /**
   * The most 64 KiB pages the instance's linear memory may grow to. Past it, a
   * build fails as if the memory were full, and the instance breaks. Set it
   * below your platform's memory limit. Omitted, only the module's own maximum
   * applies.
   */
  maximumMemoryPages?: number;
}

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
  /** The reject function of each running operation. */
  operations: Set<(error: Error) => void>;
  broken: Error | undefined;
  disposing: Promise<void> | undefined;
}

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
  if (state.operations.delete(fail) && state.operations.size === 0) exitBinding();
}

/**
 * @internal Runs `run` as one operation on `instance` and holds the binding until the result
 * settles. `run` starts synchronously, so a `dispose()` right after this call already fails it.
 * `throwIfEnded` throws once `dispose()` or a trap has failed the operation: its code keeps
 * running, and its binding calls then reach whichever instance is active.
 */
export function runOperation<T>(
  instance: WorkerdRolldownInstance | undefined,
  run: (throwIfEnded: () => void) => T | Promise<T>,
): Promise<T> {
  const state = stateOf(instance);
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

/**
 * Create one independent instance with its own linear memory. Only one
 * instance can run builds at a time, so create one at module scope and pass it
 * to every call. Disposal is asynchronous and idempotent once it has completed.
 */
export async function createInstance(
  wasmModule: WebAssembly.Module,
  options?: WorkerdInstanceOptions,
): Promise<WorkerdRolldownInstance> {
  // See "Scheduling" in internal-docs/workerd-managed-instance/implementation.md.
  if (typeof MessageChannel !== 'function') {
    throw new Error(
      '@rolldown/workerd needs the global `MessageChannel`. In workerd, use a compatibility date ' +
        'of 2025-08-15 or later, or the `expose_global_message_channel` compatibility flag.',
    );
  }
  const maximumPages = options?.maximumMemoryPages;
  if (maximumPages !== undefined && !(Number.isInteger(maximumPages) && maximumPages > 0)) {
    throw new TypeError('`maximumMemoryPages` must be a positive integer');
  }
  const maximumBytes = maximumPages === undefined ? undefined : maximumPages * PAGE_BYTES;
  const { guard, overrides } = guardedModule(wasmModule, maximumBytes);
  const loader = await createDeferredInstance(wasmModule, overrides);
  // The guard swallowed a trap in the loader's registration calls.
  if (guard.trap !== undefined) {
    await loader.dispose().catch(() => {});
    throw releaseFrames(guard.trap.error);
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
        const error = releaseFrames(new Error(DISPOSING));
        for (const fail of state.operations) {
          fail(error);
          endOperation(state, fail);
        }
      }
      // Set before the loader runs, so no new build enters a half-destroyed instance. The loader
      // destroys the emnapi context even when draining fails.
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
