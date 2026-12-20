/**
 * The instance handle of `@rolldown/workerd`. It adds what the `@napi-rs/cli` loader cannot know:
 * which calls use the instance, and that a trap or `dispose()` ended it.
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
import {
  createInstance as createDeferredInstance,
  type EmscriptenInstance,
} from './emscripten-loader.js';
import { enterBinding, exitBinding } from './binding-proxy';
import { type Guard, guardedModule, type WasmTrap } from './wasm-trap-guard';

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
   * of memory. A broken instance is never used again: the calls running on it
   * and every later call reject with the error of the trap.
   */
  readonly broken: boolean;
  /**
   * Destroy this instance's N-API environment. Calls still running on it
   * reject. If cleanup fails, the instance is still disposed and the promise
   * rejects with the error.
   */
  dispose(): Promise<void>;
}

type BindingExports = Record<string, unknown>;
type Reject = (error: Error) => void;

const DISPOSED = 'This workerd Rolldown instance has been disposed';
const DISPOSING = 'This workerd Rolldown instance is unavailable because disposal has started';
const PAGE_BYTES = 65536;
const MIB = 1024 * 1024;

interface InstanceState {
  // Dropped once disposal completes, so a retained handle keeps neither the
  // exports nor the linear memory (`guard.memory`) alive.
  loader: EmscriptenInstance | undefined;
  guard: Guard | undefined;
  exports: BindingExports | undefined;
  /** The reject function of each running `withInstance()` call. */
  operations: Set<Reject>;
  /** The reject function of each promise from a binding call that has not settled. */
  pending: Set<Reject>;
  /** Why the instance can no longer run: its trap, or disposal. */
  ended: Error | undefined;
  broken: boolean;
  disposing: Promise<void> | undefined;
  onEnd: (() => void) | undefined;
}

const states = new WeakMap<WorkerdRolldownInstance, InstanceState>();

function stateOf(instance: WorkerdRolldownInstance): InstanceState {
  const state = states.get(instance);
  if (state === undefined) {
    throw new TypeError('Expected a workerd Rolldown instance created by createInstance()');
  }
  return state;
}

function usableExports(state: InstanceState): BindingExports {
  if (state.exports === undefined) throw new Error(DISPOSED);
  if (state.ended !== undefined) throw state.ended;
  return state.exports;
}

/** @internal The exports that calls outside `withInstance()` use while `instance` is the default. */
export function bindingOf(instance: WorkerdRolldownInstance): BindingExports {
  return usableExports(stateOf(instance));
}

/** Release what an operation holds; a no-op once released. */
function endOperation(state: InstanceState, fail: Reject): void {
  if (state.operations.delete(fail) && state.operations.size === 0) exitBinding();
}

function end(state: InstanceState, error: Error): void {
  if (state.ended !== undefined) return;
  state.ended = error;
  for (const reject of state.pending) reject(error);
  state.pending.clear();
  // Release the binding here too: the `finally` in `withInstance` never runs
  // for a call whose request workerd already ended.
  for (const fail of state.operations) {
    fail(error);
    endOperation(state, fail);
  }
  state.onEnd?.();
}

/**
 * The exports the pipeline calls. Once the instance has ended, a call throws why, and a promise
 * that a call returned rejects with it, since the wasm work that would settle it never runs again.
 * Each instance has its own classes, so their members are wrapped in place.
 */
function endAwareExports(state: InstanceState, exports: BindingExports): BindingExports {
  const call = (fn: Function, thisArg: unknown, args: unknown[]): unknown => {
    if (state.ended !== undefined) throw state.ended;
    const result: unknown = Reflect.apply(fn, thisArg, args);
    // A trap in the call ended the instance and left `result` meaningless.
    if (state.ended !== undefined) throw state.ended;
    if (!(result instanceof Promise)) return result;
    return new Promise((resolve, reject) => {
      state.pending.add(reject);
      result.then(
        (value) => {
          state.pending.delete(reject);
          resolve(value);
        },
        (error) => {
          state.pending.delete(reject);
          reject(error);
        },
      );
    });
  };
  const wrapMembers = (target: object) => {
    for (const key of Reflect.ownKeys(target)) {
      if (key === 'constructor' || key === 'prototype') continue;
      const { value, get, set, writable, configurable } = Reflect.getOwnPropertyDescriptor(
        target,
        key,
      )!;
      if (typeof value === 'function' && (writable || configurable)) {
        Reflect.defineProperty(target, key, {
          value(this: unknown, ...args: unknown[]) {
            return call(value, this, args);
          },
        });
      } else if (configurable && (get || set)) {
        Reflect.defineProperty(target, key, {
          get:
            get &&
            function (this: unknown) {
              return call(get, this, []);
            },
          set:
            set &&
            function (this: unknown, newValue: unknown) {
              call(set, this, [newValue]);
            },
        });
      }
    }
  };
  const wrapped: BindingExports = {};
  for (const [name, value] of Object.entries(exports)) {
    if (typeof value !== 'function') {
      wrapped[name] = value;
      continue;
    }
    wrapMembers(value);
    if (typeof value.prototype === 'object') wrapMembers(value.prototype);
    // No `construct` trap: `new` reaches the class itself, with the class's own `prototype`.
    wrapped[name] = new Proxy(value, {
      apply: (target, thisArg, args) => call(target, thisArg, args),
    });
  }
  return wrapped;
}

/**
 * Run `fn` on `instance`: the Rolldown calls it makes, until the promise it returns settles, use
 * this instance instead of the default one. Only one instance can be in use at a time, so this
 * rejects while a call on another instance runs. If `dispose()` or a trap ends the instance
 * first, the promise rejects at once, and objects from the instance (outputs, bundles) can no
 * longer be read, so read them inside `fn`.
 */
export function withInstance<T>(
  instance: WorkerdRolldownInstance,
  fn: () => T | Promise<T>,
): Promise<T> {
  let state: InstanceState;
  try {
    state = stateOf(instance);
    enterBinding(usableExports(state));
  } catch (error) {
    return Promise.reject(error);
  }
  let fail!: Reject;
  const result = new Promise<T>((resolve, reject) => {
    // A trap inside `fn` ends the instance, and so rejects this, before `fn` returns.
    fail = reject;
    state.operations.add(fail);
    const settleError = (error: unknown) => reject(releaseFrames(error));
    try {
      Promise.resolve(fn()).then(resolve, settleError);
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

function trapError(trap: WasmTrap, maximumBytes: number | undefined, isDefault: boolean): Error {
  const limit = maximumBytes === undefined ? '' : ` (maximum ${mib(maximumBytes)})`;
  const memory = `${mib(trap.memoryBytes)} of Wasm memory in use${limit}`;
  const cause = trap.error;
  const what = !trap.outOfMemory
    ? `crashed (${cause instanceof Error ? `${cause.name}: ${cause.message}` : String(cause)}) with ${memory}`
    : trap.failedAllocationBytes === undefined
      ? `ran out of memory with ${memory}`
      : `ran out of memory: allocating ${trap.failedAllocationBytes} bytes failed with ${memory}`;
  const next = isDefault
    ? 'A new instance replaces it.'
    : 'It cannot be used again: dispose() it and create a new instance.';
  return releaseFrames(
    new Error(`The ${isDefault ? 'default ' : ''}workerd Rolldown instance ${what}. ${next}`, {
      cause,
    }),
  );
}

/**
 * Create one independent instance with its own linear memory, for `withInstance()`. Disposal is
 * asynchronous and idempotent once it has completed.
 */
export function createInstance(
  wasmModule: WebAssembly.Module,
  options?: WorkerdInstanceOptions,
): Promise<WorkerdRolldownInstance> {
  return createManagedInstance(wasmModule, options, undefined);
}

/** @internal For the default instance, `onEnd` runs once a trap or `dispose()` ends it. */
export async function createManagedInstance(
  wasmModule: WebAssembly.Module,
  options: WorkerdInstanceOptions | undefined,
  onEnd: (() => void) | undefined,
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
    exports: undefined,
    operations: new Set(),
    pending: new Set(),
    ended: undefined,
    broken: false,
    disposing: undefined,
    onEnd,
  };
  state.exports = endAwareExports(state, loader.exports);
  const instance: WorkerdRolldownInstance = Object.freeze({
    get memoryBytes(): number {
      return state.guard?.memory?.buffer.byteLength ?? 0;
    },
    get disposed(): boolean {
      return state.loader === undefined;
    },
    get broken(): boolean {
      return state.broken;
    },
    dispose(): Promise<void> {
      const { loader, guard } = state;
      if (loader === undefined || guard === undefined) return Promise.resolve();
      if (state.disposing !== undefined) return state.disposing;
      // A call can wait forever, for example on a hook of a request that
      // workerd cancelled, so disposal fails the running calls instead of
      // waiting. Their wasm work stops where it is, as after a trap.
      if (state.operations.size > 0 || state.pending.size > 0) guard.close();
      // Set before `end()` runs `onEnd`, which disposes the default instance. The loader destroys
      // the emnapi context even when draining fails.
      state.disposing = Promise.resolve()
        .then(() => loader.dispose())
        .finally(() => {
          // Objects kept from a build must not enter the disposed wasm.
          guard.close();
          state.loader = undefined;
          state.guard = undefined;
          state.exports = undefined;
        });
      end(state, releaseFrames(new Error(DISPOSING)));
      return state.disposing;
    },
  });
  states.set(instance, state);
  guard.onTrap = (trap) => {
    state.broken = true;
    end(state, trapError(trap, maximumBytes, onEnd !== undefined));
  };
  return instance;
}
