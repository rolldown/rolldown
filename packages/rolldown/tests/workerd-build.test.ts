import { describe, expect, test, vi } from 'vitest';
import * as bindingProxy from '../src/binding-workerd-proxy';
import { RolldownMagicString as stubRolldownMagicString } from '../src/workerd-stubs/binding-magic-string';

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
  }, 60_000);
});

describe('workerd build() on a caller-owned instance', () => {
  test('holds the instance until the build settles and rejects with the build error as thrown', async () => {
    let buildError: Error | undefined;
    let disposeCalls = 0;
    vi.resetModules();
    vi.doMock('../src/binding.cjs', () => ({ __isWorkerdBindingProxy: true }));
    vi.doMock('../src/api/build', () => ({
      build: async () => {
        if (buildError) throw buildError;
        return { output: [] };
      },
    }));
    vi.doMock('../src/rolldown-binding.wasip1-deferred.js', () => ({
      createInstance: async () => ({
        exports: {},
        memoryBytes: 65_536,
        disposed: false,
        async dispose() {
          disposeCalls += 1;
        },
      }),
    }));
    try {
      const workerd = await import('../src/workerd');
      const instance = await workerd.createInstance({} as WebAssembly.Module);

      const missingInstance = new TypeError(
        'Expected a workerd Rolldown instance created by createInstance(); ' +
          'pass it as the `instance` option',
      );
      const untyped = workerd as Record<keyof typeof workerd, (...args: unknown[]) => unknown>;
      await expect(workerd.build({ input: 'x' } as never)).rejects.toThrowError(missingInstance);
      await expect(untyped.build()).rejects.toThrowError(missingInstance);
      await expect(untyped.transform('a.ts', 'let x')).rejects.toThrowError(missingInstance);
      await expect(untyped.minify('a.js', 'let x')).rejects.toThrowError(missingInstance);

      // Entry is synchronous: a dispose() made right after build() is refused.
      const building = workerd.build({ instance, input: 'x' });
      await expect(instance.dispose()).rejects.toThrow(/with 1 active binding operation;/);
      await expect(building).resolves.toEqual({ output: [] });

      // The build error itself, with its own `cause`, and the instance is released.
      const cause = new Error('own cause');
      buildError = new Error('build failed', { cause });
      await expect(workerd.build({ instance, input: 'x' })).rejects.toBe(buildError);
      expect(buildError.cause).toBe(cause);
      buildError = undefined;

      await instance.dispose();
      expect(disposeCalls).toBe(1);
      expect(instance.disposed).toBe(true);
      await expect(workerd.build({ instance, input: 'x' })).rejects.toThrow(
        'This workerd Rolldown instance has been disposed',
      );
    } finally {
      vi.doUnmock('../src/binding.cjs');
      vi.doUnmock('../src/api/build');
      vi.doUnmock('../src/rolldown-binding.wasip1-deferred.js');
      vi.resetModules();
    }
  });
});
