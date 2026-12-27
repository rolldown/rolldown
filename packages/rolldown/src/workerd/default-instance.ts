/**
 * The instance that calls outside `withInstance()` use. `start-default-instance-*.ts` creates it
 * when the package is imported, and a new one replaces it once a trap or `dispose()` ends it.
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
import { setDefaultBinding } from './binding-proxy';
import { bindingOf, createManagedInstance, type WorkerdRolldownInstance } from './managed-instance';

let loadWasm: () => Promise<WebAssembly.Module>;
let wasmModule: WebAssembly.Module | undefined;
let current: Promise<WorkerdRolldownInstance>;
let failed = false;

/** @internal */
export function startDefaultInstance(load: () => Promise<WebAssembly.Module>): Promise<void> {
  loadWasm = load;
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
  const creating: Promise<WorkerdRolldownInstance> = after.then(async () => {
    wasmModule ??= await loadWasm();
    return createManagedInstance(wasmModule, undefined, () => {
      setDefaultBinding(
        new Error(
          'The default workerd Rolldown instance has ended, and a new one is being created. ' +
            'Retry the call',
        ),
      );
      current = create(creating.then((ended) => ended.dispose()).catch(() => {}));
    });
  });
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
 * crash.
 */
export function getDefaultInstance(): Promise<WorkerdRolldownInstance> {
  if (failed) current = create(Promise.resolve());
  return current;
}
