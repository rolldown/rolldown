import vm from 'node:vm';
import { describe, expect, test, vi } from 'vitest';
import type { Plugin } from '../src';
import * as bindingProxy from '../src/binding-workerd-proxy';
import { RolldownMagicString as stubRolldownMagicString } from '../src/workerd-stubs/binding-magic-string';
import type * as workerdEntryTypes from '../src/workerd';

// `@napi-rs/cli` reports the loaded flavor's `platformArchABI`; the Rust
// `get_runtime_capabilities()` report spells the same artifact differently.
const CAPABILITY_TARGET_TO_BINDING_TARGET: Record<string, string> = {
  native: 'native',
  wasi: 'wasm32-wasip1',
  'wasi-threads': 'wasm32-wasi',
};

describe('binding-workerd-proxy', () => {
  test('reports the static threadless capability contract while inactive', () => {
    const capabilities = bindingProxy.getRuntimeCapabilities();
    expect(capabilities).toMatchObject({
      devSupported: false,
      flavor: 'CurrentThread',
      target: 'wasi',
      threads: false,
      wasi: true,
      watchSupported: false,
    });
    // The invariants the native `get_runtime_capabilities()` report holds.
    expect(capabilities.threads).toBe(capabilities.flavor === 'MultiThread');
    expect(capabilities.wasi).toBe(capabilities.target !== 'native');
    expect(bindingProxy.__napiBindingTarget).toBe(
      CAPABILITY_TARGET_TO_BINDING_TARGET[capabilities.target],
    );
    // `workerd-build.ts` detects a workerd bundle by this marker.
    expect(bindingProxy.__isWorkerdBindingProxy).toBe(true);
  });

  test('forwards calls to the active exports and fails closed when inactive', () => {
    const parseSyncLoose = bindingProxy.lazyExport('parseSync') as (...args: unknown[]) => unknown;
    const BindingBundler = bindingProxy.lazyExport('BindingBundler');
    expect(() => parseSyncLoose('a.js', 'let x')).toThrowError(
      /'parseSync' was used outside an active build/,
    );

    class FakeBundler {
      static tag = 'fake-bundler';
      args: unknown[];
      constructor(...args: unknown[]) {
        this.args = args;
      }
    }
    const fakeExports = {
      parseSync: (...args: unknown[]) => ['parsed', ...args],
      BindingBundler: FakeBundler,
      getRuntimeCapabilities: () => ({ delegated: true }),
    };

    bindingProxy.__enterWorkerdBinding(fakeExports);
    try {
      expect(parseSyncLoose('a.js', 'let x')).toStrictEqual(['parsed', 'a.js', 'let x']);
      const bundler = new BindingBundler();
      expect(bundler).toBeInstanceOf(FakeBundler);
      expect(BindingBundler.tag).toBe('fake-bundler');
      expect(bindingProxy.getRuntimeCapabilities()).toStrictEqual({ delegated: true });
    } finally {
      bindingProxy.__exitWorkerdBinding(fakeExports);
    }

    expect(() => new BindingBundler()).toThrowError(
      /'BindingBundler' was used outside an active build/,
    );
    expect(bindingProxy.getRuntimeCapabilities().target).toBe('wasi');
  });

  test('reference-counts one instance and rejects a second concurrent instance', () => {
    const first = { parseSync: () => 'first' };
    const second = { parseSync: () => 'second' };
    const parseSync = bindingProxy.lazyExport('parseSync') as () => unknown;

    bindingProxy.__enterWorkerdBinding(first);
    try {
      bindingProxy.__enterWorkerdBinding(first);
      try {
        expect(() => bindingProxy.__enterWorkerdBinding(second)).toThrowError(
          /Another workerd Rolldown instance is currently active/,
        );
      } finally {
        bindingProxy.__exitWorkerdBinding(first);
      }
      // Still active: one reference remains.
      expect(parseSync()).toBe('first');
    } finally {
      bindingProxy.__exitWorkerdBinding(first);
    }
    expect(() => parseSync()).toThrowError(/outside an active build/);
    // Releasing a non-active exports object is a safe no-op.
    bindingProxy.__exitWorkerdBinding(second);
  });

  test('supports instanceof and prototype reads while active', () => {
    class FakeBundler {}
    const fakeExports = { BindingBundler: FakeBundler };
    const BindingBundler = bindingProxy.lazyExport('BindingBundler');
    expect(BindingBundler.name).toBe('BindingBundler');
    expect(() => ({}) instanceof BindingBundler).toThrowError(/outside an active build/);
    bindingProxy.__enterWorkerdBinding(fakeExports);
    try {
      expect(BindingBundler.prototype).toBe(FakeBundler.prototype);
      expect(new BindingBundler() instanceof BindingBundler).toBe(true);
      expect(new FakeBundler() instanceof BindingBundler).toBe(true);
      expect({} instanceof BindingBundler).toBe(false);
    } finally {
      bindingProxy.__exitWorkerdBinding(fakeExports);
    }
  });

  test('caches enum objects from the first active instance', () => {
    const enumValue = { Error: 0, Warn: 1 };
    const fakeExports = { BindingLogLevel: enumValue };
    const logLevel = bindingProxy.lazyExport('BindingLogLevel') as Record<string, number>;
    expect(() => logLevel.Error).toThrowError(/outside an active build/);
    bindingProxy.__enterWorkerdBinding(fakeExports);
    try {
      expect(logLevel.Warn).toBe(1);
    } finally {
      bindingProxy.__exitWorkerdBinding(fakeExports);
    }
    // Enum objects are artifact constants: the cache outlives the instance.
    expect(logLevel.Error).toBe(0);
  });
});

describe('workerd stubs', () => {
  test('binding-magic-string stub is instanceof-safe and rejects construction', () => {
    const stubConstructor = stubRolldownMagicString as unknown as new () => unknown;
    expect(({ code: 'x' } as unknown as object) instanceof stubConstructor).toBe(false);
    expect((null as any) instanceof stubConstructor).toBe(false);
    expect(() => new stubConstructor()).toThrowError(
      /MagicString is not supported in the workerd build yet/,
    );
  });
});

describe('workerd build() source entry', () => {
  test('rejects outside a bundled workerd context with a clear error', async () => {
    const { build } = await import('../src/workerd-build');
    const fakeInstance = { dispose() {} };
    await expect(build({ instance: fakeInstance as never, input: 'x' })).rejects.toThrowError(
      /only functional from the bundled @rolldown\/workerd entry/,
    );
    await expect(build({ input: 'x' } as never)).rejects.toThrowError(
      /exactly one of `instance` or `wasmModule`/,
    );
    await expect(build({ instance: fakeInstance, wasmModule: {} } as never)).rejects.toThrowError(
      /exactly one of `instance` or `wasmModule`/,
    );
  }, 60_000);
});

describe('workerd build() private-instance disposal', () => {
  test('retries a failed private dispose, then reports one that keeps failing and releases it', async () => {
    let live = 0;
    let failDisposals = 0;
    let disposeCalls = 0;
    let buildError: Error | undefined;
    vi.resetModules();
    vi.doMock('../src/binding.cjs', () => ({ __isWorkerdBindingProxy: true }));
    vi.doMock('../src/api/build', () => ({
      build: async () => {
        if (buildError) throw buildError;
        return { output: [] };
      },
    }));
    // The loader's documented retryable failure: native cleanup still queued.
    vi.doMock('../src/rolldown-binding.wasip1-deferred.js', () => ({
      getDeferredRuntimeStats: () => ({ liveInstances: live }),
      createInstance: async () => {
        live += 1;
        let disposed = false;
        return {
          exports: {},
          memory: new WebAssembly.Memory({ initial: 1, maximum: 1 }),
          memoryBytes: 65_536,
          get disposed() {
            return disposed;
          },
          async dispose() {
            if (disposed) return;
            disposeCalls += 1;
            if (failDisposals > 0) {
              failDisposals -= 1;
              throw Object.assign(new Error('1 queued settlement(s); retry dispose()'), {
                code: 'ERR_NAPI_WASI_CLEANUP_PENDING',
              });
            }
            disposed = true;
            live -= 1;
          },
        };
      },
    }));
    try {
      const workerd = await import('../src/workerd');
      const module = {} as WebAssembly.Module;
      const liveInstances = () => workerd.getWorkerdRuntimeStats().liveInstances;

      // The first dispose rejects right after the build; the retry frees it.
      failDisposals = 1;
      await expect(workerd.build({ wasmModule: module, input: 'x' })).resolves.toEqual({
        output: [],
      });
      expect(disposeCalls).toBe(2);
      expect(liveInstances()).toBe(0);

      // Build and every retry fail: the build error stays primary, with the
      // dispose error as its cause, after exactly three tries.
      failDisposals = Number.POSITIVE_INFINITY;
      buildError = new Error('build failed');
      disposeCalls = 0;
      const failure = await workerd
        .build({ wasmModule: module, input: 'x' })
        .catch((error: unknown) => error);
      expect(failure).toBe(buildError);
      expect((failure as Error).cause).toMatchObject({ code: 'ERR_NAPI_WASI_CLEANUP_PENDING' });
      expect(disposeCalls).toBe(3);
      // The mock counts an instance live until a dispose succeeds.
      expect(liveInstances()).toBe(1);

      // The handle was released, not kept: nothing retries its dispose.
      failDisposals = 0;
      buildError = undefined;
      const next = await workerd.createInstance(module);
      expect(disposeCalls).toBe(3);
      await expect(workerd.build({ instance: next, input: 'x' })).resolves.toEqual({ output: [] });
      expect(disposeCalls).toBe(3);
      expect(liveInstances()).toBe(2);

      // Entry is synchronous: a dispose() made right after build() is refused.
      const building = workerd.build({ instance: next, input: 'x' });
      const disposing = next.dispose();
      await expect(disposing).rejects.toThrow(/with 1 active binding operation/);
      await expect(building).resolves.toEqual({ output: [] });
      expect(next.disposed).toBe(false);
      await next.dispose();
      expect(liveInstances()).toBe(1);
    } finally {
      vi.doUnmock('../src/binding.cjs');
      vi.doUnmock('../src/api/build');
      vi.doUnmock('../src/rolldown-binding.wasip1-deferred.js');
      vi.resetModules();
    }
  });

  const pluginError = new Error('plugin failed');
  const ownCause = new Error('own cause');

  // `generate()` reports `pluginError`, and every private dispose rejects with
  // the loader's retryable error, so `build({ wasmModule })` gives up after three tries.
  async function withStuckPrivateDispose(
    body: (workerd: typeof workerdEntryTypes, disposeCalls: () => number) => Promise<void>,
  ): Promise<void> {
    let disposeCalls = 0;
    vi.resetModules();
    vi.doMock('../src/binding.cjs', () => ({
      __isWorkerdBindingProxy: true,
      BindingBundler: class {
        closed = false;
        async generate() {
          return { isBindingErrors: true, errors: [{ type: 'JsError', field0: pluginError }] };
        }
        async close() {
          this.closed = true;
        }
      },
    }));
    vi.doMock('../src/utils/create-bundler-option', () => ({
      createBundlerOptions: async () => ({}),
    }));
    vi.doMock('../src/rolldown-binding.wasip1-deferred.js', () => ({
      getDeferredRuntimeStats: () => ({ liveInstances: 0 }),
      createInstance: async () => ({
        exports: {},
        memory: new WebAssembly.Memory({ initial: 1, maximum: 1 }),
        memoryBytes: 65_536,
        disposed: false,
        async dispose() {
          disposeCalls += 1;
          throw Object.assign(new Error('1 queued settlement(s); retry dispose()'), {
            code: 'ERR_NAPI_WASI_CLEANUP_PENDING',
          });
        },
      }),
    }));
    try {
      await body(await import('../src/workerd'), () => disposeCalls);
    } finally {
      vi.doUnmock('../src/binding.cjs');
      vi.doUnmock('../src/utils/create-bundler-option');
      vi.doUnmock('../src/rolldown-binding.wasip1-deferred.js');
      vi.resetModules();
    }
  }

  // An `options` hook error reaches the private dispose as thrown.
  function rejectionFromOptionsHook(
    workerd: typeof workerdEntryTypes,
    thrown: unknown,
  ): Promise<unknown> {
    const plugin: Plugin = {
      name: 'throws-from-options',
      options() {
        throw thrown;
      },
    };
    return workerd
      .build({ wasmModule: {} as WebAssembly.Module, input: 'x', plugins: [plugin] })
      .catch((error: unknown) => error);
  }

  // Through the real `RolldownBuild` failure path.
  test('a failed build keeps a stuck private dispose as its `cause`', async () => {
    await withStuckPrivateDispose(async (workerd, disposeCalls) => {
      const failure = (await workerd
        .build({ wasmModule: {} as WebAssembly.Module, input: 'x' })
        .catch((error: unknown) => error)) as Error & { errors?: unknown[] };
      expect(failure).toBeInstanceOf(Error);
      expect(failure.message).toMatch(/^Build failed with 1 error/);
      expect(failure.errors).toEqual([pluginError]);
      expect(disposeCalls()).toBe(3);
      expect(failure.cause).toMatchObject({ code: 'ERR_NAPI_WASI_CLEANUP_PENDING' });
    });
  });

  test.each<[string, PropertyDescriptor]>([
    ['read-only', { value: ownCause, writable: false, configurable: true }],
    ['getter-only', { get: () => ownCause, configurable: true }],
    [
      'throwing-setter',
      {
        get: () => ownCause,
        set() {
          throw new RangeError('cause setter failed');
        },
        configurable: true,
      },
    ],
  ])('a stuck private dispose joins a %s `cause` and keeps the build error', async (_, cause) => {
    await withStuckPrivateDispose(async (workerd, disposeCalls) => {
      const hookError = new Error('options hook failed');
      Object.defineProperty(hookError, 'cause', cause);
      expect(await rejectionFromOptionsHook(workerd, hookError)).toBe(hookError);
      expect(disposeCalls()).toBe(3);
      expect(hookError.cause).toBeInstanceOf(AggregateError);
      const [first, second] = (hookError.cause as AggregateError).errors;
      expect(first).toBe(ownCause);
      expect(second).toMatchObject({ code: 'ERR_NAPI_WASI_CLEANUP_PENDING' });
    });
  });

  test('a stuck private dispose becomes the `cause` of a build error from another realm', async () => {
    await withStuckPrivateDispose(async (workerd) => {
      const hookError = vm.runInNewContext('new Error("options hook failed")') as Error;
      expect(hookError).not.toBeInstanceOf(Error);
      expect(await rejectionFromOptionsHook(workerd, hookError)).toBe(hookError);
      expect(hookError.cause).toMatchObject({ code: 'ERR_NAPI_WASI_CLEANUP_PENDING' });
    });
  });

  // Nothing else is thrown in place of a build error that cannot carry the
  // disposal error.
  test('a frozen build error is rethrown unchanged when the private dispose is stuck', async () => {
    await withStuckPrivateDispose(async (workerd, disposeCalls) => {
      const hookError = Object.freeze(new Error('options hook failed', { cause: ownCause }));
      expect(await rejectionFromOptionsHook(workerd, hookError)).toBe(hookError);
      expect(disposeCalls()).toBe(3);
      expect(hookError.cause).toBe(ownCause);
    });
  });

  test('a thrown primitive is rethrown unchanged when the private dispose is stuck', async () => {
    await withStuckPrivateDispose(async (workerd, disposeCalls) => {
      expect(await rejectionFromOptionsHook(workerd, 'options hook failed')).toBe(
        'options hook failed',
      );
      expect(disposeCalls()).toBe(3);
    });
  });
});
