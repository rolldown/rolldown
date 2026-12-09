/**
 * The instance handle `@rolldown/workerd` exposes.
 *
 * The `@napi-rs/cli` deferred loader owns everything below the N-API boundary:
 * module validation, a fresh claimed Memory per instance, per-instance
 * CurrentThread hosts, the settlement barrier and a retryable `dispose()`.
 * This layer adds only what the loader cannot know: which operations are
 * using the instance, and that a trap in its wasm code broke it.
 *
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
import {
  createInstance as createDeferredInstance,
  WASM_MEMORY,
  type WasiBinding,
  type WasiInstance,
  type WasiModuleInput,
} from './wasip1/rolldown-binding.wasip1-deferred.js';
import * as bindingNamespace from './binding.cjs';
import { __enterWorkerdBinding, __exitWorkerdBinding } from './binding-workerd-proxy';
import { wasmTrapGuardOf, type WasmTrap } from './workerd-wasm-trap-guard';

/** A precompiled threadless Rolldown Wasm module, or a promise for one. */
export type WorkerdModuleInput = WasiModuleInput;

/**
 * The size of the linear memory the instance allocates. Omitted, it is
 * `initialPages..maximumPages` of the loader's compiled descriptor.
 * `initialMemoryPages` must be at least that `initialPages` (128): the module
 * is linked with it as its minimum.
 */
export interface WorkerdInstanceOptions {
  initialMemoryPages?: number;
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
   * Destroy this instance's N-API environment. Rejects while a build uses the
   * instance, unless the instance is broken. If cleanup rejects, a healthy
   * instance stays undisposed and a later call retries it; a broken instance
   * is disposed anyway.
   */
  dispose(): Promise<void>;
}

const DISPOSED = 'This workerd Rolldown instance has been disposed';
const DISPOSING = 'This workerd Rolldown instance is unavailable because disposal has started';

/** One call (`build()`, `transform()`, `minify()`) using the instance. */
interface Operation {
  /** Rejects the operation's result; set before the operation runs. */
  fail: (error: Error) => void;
}

interface InstanceState {
  // Dropped once disposal completes, so a retained handle keeps neither the
  // exports nor the linear memory alive.
  loader: WasiInstance | undefined;
  operations: Set<Operation>;
  broken: Error | undefined;
  disposalStarted: boolean;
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

function usableLoader(state: InstanceState): WasiInstance {
  if (state.loader === undefined) throw new Error(DISPOSED);
  if (state.broken !== undefined) throw state.broken;
  if (state.disposalStarted) throw new Error(DISPOSING);
  return state.loader;
}

/**
 * @internal The raw binding exports, kept off the public handle: anything
 * taken from them outside a build is not counted by `dispose()`, and once held
 * past disposal keeps the dead instance's memory alive. Throws once disposal
 * has started or the instance broke.
 */
export function instanceExports(instance: WorkerdRolldownInstance | undefined): WasiBinding {
  return usableLoader(stateOf(instance)).exports;
}

/** Release what `operation` holds; a no-op once released. */
function releaseOperation(state: InstanceState, operation: Operation): void {
  if (!state.operations.delete(operation)) return;
  // `dispose()` releases every operation before it drops the loader.
  __exitWorkerdBinding(state.loader!.exports);
}

/**
 * @internal Run `run` as one operation on `instance`: refuse a disposed or
 * broken instance, make it the active binding of this module copy, and hold it
 * until the result settles. If the instance traps meanwhile, the result
 * rejects with the trap's error. `run` starts synchronously, so a `dispose()`
 * made right after this call is refused instead of starting first.
 */
export function runOperation<T>(
  instance: WorkerdRolldownInstance | undefined,
  run: () => T | Promise<T>,
): Promise<T> {
  const state = stateOf(instance);
  // Throws while another instance is the active binding.
  __enterWorkerdBinding(usableLoader(state).exports);
  const operation: Operation = { fail: () => {} };
  state.operations.add(operation);
  const result = new Promise<T>((resolve, reject) => {
    // A trap inside `run` breaks the instance, and so rejects this, before
    // `run` returns.
    operation.fail = reject;
    let value: T | Promise<T>;
    try {
      value = run();
    } catch (error) {
      reject(state.broken ?? error);
      return;
    }
    Promise.resolve(value).then(resolve, (error: unknown) => reject(state.broken ?? error));
  });
  return result.finally(() => releaseOperation(state, operation));
}

const MIB = 1024 * 1024;

function mib(bytes: number): string {
  return `${Number((bytes / MIB).toFixed(1))} MiB`;
}

function trapError(trap: WasmTrap, maximumBytes: number): Error {
  const memory = `${mib(trap.memoryBytes)} of Wasm memory in use (maximum ${mib(maximumBytes)})`;
  const cause = trap.error;
  const what =
    trap.failedAllocationBytes === undefined
      ? `crashed (${cause instanceof Error ? `${cause.name}: ${cause.message}` : String(cause)}) with ${memory}`
      : `ran out of memory: allocating ${trap.failedAllocationBytes} bytes failed with ${memory}`;
  const error = new Error(
    `The workerd Rolldown instance ${what}. It cannot be used again: ` +
      'dispose() it and create a new instance.',
    { cause },
  );
  // Reading a stack formats it. Until then V8 keeps its frames, which reach
  // the dead instance's memory, alive with the error.
  Reflect.get(error, 'stack');
  if (cause instanceof Error) Reflect.get(cause, 'stack');
  return error;
}

/**
 * Create one independent instance on a linear memory no other instance has
 * used. Only one instance can run builds at a time, so create one at module
 * scope and pass it to every call. Dispose it once no build uses it; disposal
 * is asynchronous and idempotent once it has completed.
 */
export async function createInstance(
  wasmInput: WorkerdModuleInput,
  options?: WorkerdInstanceOptions,
): Promise<WorkerdRolldownInstance> {
  // Only the page counts reach the loader: a caller Memory could be handed to
  // a second bundled copy of this entry, whose loader would not know it is
  // already in use.
  const loader = await createDeferredInstance(await wasmInput, {
    initialMemoryPages: options?.initialMemoryPages,
    maximumMemoryPages: options?.maximumMemoryPages,
  });
  // Only the workerd bundles install the guard (see `guardWorkerdWasmBoundary`
  // in `build.ts`); the source entry the tests import runs without one.
  const guard = wasmTrapGuardOf(loader.exports);
  if (
    guard === undefined &&
    (bindingNamespace as { __isWorkerdBindingProxy?: unknown }).__isWorkerdBindingProxy === true
  ) {
    await loader.dispose();
    throw new Error(
      'This @rolldown/workerd bundle creates instances without the Wasm trap guard; ' +
        'see guardWorkerdWasmBoundary in packages/rolldown/build.ts',
    );
  }
  const state: InstanceState = {
    loader,
    operations: new Set(),
    broken: undefined,
    disposalStarted: false,
    disposing: undefined,
  };
  const instance: WorkerdRolldownInstance = Object.freeze({
    get memoryBytes(): number {
      return state.loader === undefined ? 0 : state.loader.memoryBytes;
    },
    get disposed(): boolean {
      return state.loader === undefined;
    },
    get broken(): boolean {
      return state.broken !== undefined;
    },
    dispose(): Promise<void> {
      if (state.loader === undefined) return Promise.resolve();
      if (state.disposing !== undefined) return state.disposing;
      if (state.broken === undefined && state.operations.size > 0) {
        const n = state.operations.size;
        return Promise.reject(
          new Error(
            `Cannot dispose this workerd Rolldown instance with ${n} active binding ` +
              `operation${n === 1 ? '' : 's'}; await active operations and close every ` +
              'binding object first',
          ),
        );
      }
      // Set before the loader tears the environment down, so no new build can
      // enter a half-destroyed instance.
      state.disposalStarted = true;
      // A broken instance's operations have already failed; release what they hold.
      for (const operation of state.operations) releaseOperation(state, operation);
      const disposing = state.loader.dispose().then(
        () => {
          state.loader = undefined;
        },
        (error: unknown) => {
          // A broken instance has nothing left to retry: its wasm never runs
          // again, so dropping it is all disposal can still do.
          if (state.broken !== undefined) {
            state.loader = undefined;
            return;
          }
          // The loader keeps a failed disposal retryable; so does this handle.
          state.disposing = undefined;
          throw error;
        },
      );
      state.disposing = disposing;
      return disposing;
    },
  });
  states.set(instance, state);
  guard?.onTrap((trap) => {
    const maximumPages = options?.maximumMemoryPages ?? WASM_MEMORY.maximumPages;
    const error = trapError(trap, maximumPages * WASM_MEMORY.pageBytes);
    state.broken = error;
    for (const operation of state.operations) operation.fail(error);
  });
  if (state.broken !== undefined) {
    await instance.dispose();
    throw state.broken;
  }
  return instance;
}
