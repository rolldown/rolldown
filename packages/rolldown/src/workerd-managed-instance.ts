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
import { __enterWorkerdBinding, __exitWorkerdBinding } from './binding-workerd-proxy';
import { guardedModule, type WasmTrap } from './workerd-wasm-trap-guard';

/** The compiled Rolldown Wasm module (`@rolldown/workerd/wasm`), its bytes, or a promise for either. */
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
   * Destroy this instance's N-API environment. Rejects while a build uses the
   * instance, unless the instance is broken. If cleanup rejects, a healthy
   * instance stays undisposed and a later call retries it; a broken instance
   * is disposed anyway.
   */
  dispose(): Promise<void>;
}

const DISPOSED = 'This workerd Rolldown instance has been disposed';
const DISPOSING = 'This workerd Rolldown instance is unavailable because disposal has started';
const PAGE_BYTES = 65536;
const MIB = 1024 * 1024;

/** One call (`build()`, `transform()`, `minify()`) using the instance. */
interface Operation {
  /** Rejects the operation's result; set before the operation runs. */
  fail: (error: Error) => void;
}

interface InstanceState {
  // Dropped once disposal completes, so a retained handle keeps neither the
  // exports nor the linear memory alive.
  loader: EmscriptenInstance | undefined;
  memory: WebAssembly.Memory | undefined;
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

function usableLoader(state: InstanceState): EmscriptenInstance {
  if (state.loader === undefined) throw new Error(DISPOSED);
  if (state.broken !== undefined) throw state.broken;
  if (state.disposalStarted) throw new Error(DISPOSING);
  return state.loader;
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

async function compiledModule(input: WorkerdModuleInput): Promise<WebAssembly.Module> {
  const source = await input;
  return source instanceof WebAssembly.Module ? source : WebAssembly.compile(source);
}

/**
 * Create one independent instance with its own linear memory. Only one
 * instance can run builds at a time, so create one at module scope and pass it
 * to every call. Dispose it once no build uses it; disposal is asynchronous and
 * idempotent once it has completed.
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
  const { guard, overrides, failed } = guardedModule(wasmModule, maximumBytes);
  const loader = await Promise.race([createDeferredInstance(wasmModule, overrides), failed]);
  // The guard swallowed a trap in the loader's registration calls.
  if (guard.trap !== undefined) throw guard.trap.error;
  const state: InstanceState = {
    loader,
    memory: guard.memory,
    operations: new Set(),
    broken: undefined,
    disposalStarted: false,
    disposing: undefined,
  };
  const instance: WorkerdRolldownInstance = Object.freeze({
    get memoryBytes(): number {
      return state.loader === undefined ? 0 : (state.memory?.buffer.byteLength ?? 0);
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
      const drop = () => {
        state.loader = undefined;
        state.memory = undefined;
      };
      const disposing = state.loader.dispose().then(drop, (error: unknown) => {
        // A broken instance has nothing left to retry: its wasm never runs
        // again, so dropping it is all disposal can still do.
        if (state.broken !== undefined) {
          drop();
          return;
        }
        // The loader keeps a failed disposal retryable; so does this handle.
        state.disposing = undefined;
        throw error;
      });
      state.disposing = disposing;
      return disposing;
    },
  });
  states.set(instance, state);
  guard.onTrap((trap) => {
    const error = trapError(trap, maximumBytes);
    state.broken = error;
    for (const operation of state.operations) operation.fail(error);
  });
  return instance;
}
