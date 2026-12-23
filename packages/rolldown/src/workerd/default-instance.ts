/**
 * The instance that calls outside `withInstance()` use. In workerd, `start-default-instance.ts`
 * creates it when the package is imported, and a new one replaces it once a trap or `dispose()`
 * ends it. See internal-docs/workerd-managed-instance/implementation.md.
 */
import { NO_DEFAULT_INSTANCE, setDefaultBinding } from './binding-proxy';
import { bindingOf, createManagedInstance, type WorkerdRolldownInstance } from './managed-instance';

let wasmModule: WebAssembly.Module | undefined;
let current: Promise<WorkerdRolldownInstance> | undefined;
let failed = false;

/** @internal */
export function startDefaultInstance(module: WebAssembly.Module): Promise<void> {
  wasmModule = module;
  current = create(Promise.resolve());
  // A failure reaches the calls instead of the import.
  return current.then(
    () => {},
    () => {},
  );
}

/** Create the default instance once `after` settles. The returned promise never goes unhandled. */
function create(after: Promise<unknown>): Promise<WorkerdRolldownInstance> {
  failed = false;
  const creating: Promise<WorkerdRolldownInstance> = after.then(() =>
    createManagedInstance(wasmModule!, undefined, () => {
      setDefaultBinding(
        new Error(
          'The default workerd Rolldown instance has ended, and a new one is being created. ' +
            'Retry the call',
        ),
      );
      current = create(creating.then((ended) => ended.dispose()).catch(() => {}));
    }),
  );
  creating.then(
    (instance) => setDefaultBinding(bindingOf(instance)),
    (error) => {
      failed = true;
      setDefaultBinding(error);
    },
  );
  return creating;
}

/**
 * The default instance, once it is ready. Calls outside `withInstance()` use it. Disposing it is
 * allowed, for example once `memoryBytes` passes a limit: a new instance replaces it, as after a
 * crash. Only workerd has a default instance.
 */
export function getDefaultInstance(): Promise<WorkerdRolldownInstance> {
  if (current === undefined) return Promise.reject(new Error(NO_DEFAULT_INSTANCE));
  if (failed) current = create(Promise.resolve());
  return current;
}
