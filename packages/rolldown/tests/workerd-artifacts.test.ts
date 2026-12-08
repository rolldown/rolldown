// These tests need what `just build-workerd` builds: the single-thread wasm in
// `src/wasip1` and the `@rolldown/workerd` dist. `test:main` leaves this file out and
// `test:workerd` runs it; CI runs it in the WASI job, right after that job builds both.
import { spawnSync } from 'node:child_process';
import { Buffer as NodeBuffer } from 'node:buffer';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { describe, expect, test, vi } from 'vitest';
import {
  getDeferredRuntimeStats,
  WASM_MEMORY,
} from '../src/wasip1/rolldown-binding.wasip1-deferred.js';
import type { PluginContext } from '../src/plugin/plugin-context';
import type { OutputChunk } from '../src/types/rolldown-output';
import * as sourceWorkerd from '../src/workerd';
import { instanceExports, runOperation } from '../src/workerd-managed-instance';

const { createInstance } = sourceWorkerd;

const wasmPath = fileURLToPath(
  new URL('../src/wasip1/rolldown-binding.wasm32-wasip1.wasm', import.meta.url),
);
const distDir = new URL('../../workerd/dist/', import.meta.url);
const distWorkerdPath = fileURLToPath(new URL('workerd.mjs', distDir));
const distWasmPath = fileURLToPath(new URL('rolldown-binding.wasm32-wasip1.wasm', distDir));
for (const file of [wasmPath, distWorkerdPath, distWasmPath]) {
  if (!existsSync(file)) {
    throw new Error(`Missing ${file}. Build it first with \`just build-workerd\`.`);
  }
}
const managedInstancePath = new URL('../src/workerd-managed-instance.ts', import.meta.url);

describe.sequential('managed workerd loader with the single-thread wasm', () => {
  test(
    'owns independent concurrent instances with idempotent disposal',
    { timeout: 60_000 },
    async () => {
      const module = await WebAssembly.compile(await readFile(wasmPath));
      const before = getDeferredRuntimeStats();
      const callerMemory = new WebAssembly.Memory({ initial: 1, maximum: 1 });
      const [first, second] = await Promise.all([
        createInstance(module),
        // Not an option of this entry: a caller Memory never reaches the loader.
        createInstance(Promise.resolve(module), { memory: callerMemory } as never),
      ]);

      expect(first.memoryBytes).toBeGreaterThanOrEqual(WASM_MEMORY.initialBytes);
      // The loader allocated it: the 1-page caller Memory is below the module's minimum.
      expect(second.memoryBytes).toBeGreaterThanOrEqual(WASM_MEMORY.initialBytes);
      expect(instanceExports(first).getRuntimeCapabilities()).toMatchObject({
        target: 'wasi',
        flavor: 'CurrentThread',
        watchSupported: false,
      });
      expect(getDeferredRuntimeStats()).toMatchObject({
        createdInstances: before.createdInstances + 2,
        liveInstances: before.liveInstances + 2,
      });

      await first.dispose();
      await first.dispose();
      expect(first.disposed).toBe(true);
      expect(first.memoryBytes).toBe(0);
      expect(() => instanceExports(first)).toThrow(
        'This workerd Rolldown instance has been disposed',
      );
      expect(getDeferredRuntimeStats().liveInstances).toBe(before.liveInstances + 1);

      await second.dispose();
      expect(getDeferredRuntimeStats().liveInstances).toBe(before.liveInstances);
    },
  );

  test(
    'counts each running operation and refuses dispose until every one settles',
    { timeout: 60_000 },
    async () => {
      const module = await WebAssembly.compile(await readFile(wasmPath));
      const [first, second] = await Promise.all([createInstance(module), createInstance(module)]);
      const finish: Array<() => void> = [];
      const pending = () => new Promise<void>((resolve) => finish.push(resolve));
      try {
        const running = [runOperation(first, pending), runOperation(first, pending)];
        await expect(first.dispose()).rejects.toThrow(
          'Cannot dispose this workerd Rolldown instance with 2 active binding operations; ' +
            'await active operations and close every binding object first',
        );
        expect(first.disposed).toBe(false);
        // One active instance per module copy.
        expect(() => runOperation(second, () => {})).toThrow(
          /Another workerd Rolldown instance is currently active/,
        );

        finish[0]();
        await running[0];
        await expect(first.dispose()).rejects.toThrow(/with 1 active binding operation;/);
        finish[1]();
        await running[1];

        await runOperation(second, () => {});
        await first.dispose();
        expect(() => runOperation(first, () => {})).toThrow(
          'This workerd Rolldown instance has been disposed',
        );
        expect(() => runOperation({} as never, () => {})).toThrow(TypeError);
      } finally {
        await first.dispose();
        await second.dispose();
      }
    },
  );

  test(
    'starts at the 8 MiB initial floor and stays in the Workers budget through repeated builds',
    { timeout: 60_000 },
    async () => {
      const module = await WebAssembly.compile(await readFile(wasmPath));
      const moduleCount = 256;
      for (let round = 0; round < 3; round += 1) {
        const instance = await createInstance(module);
        // `napi.wasm.threadlessInitialMemory` (128 pages): the 4 MiB stack, static data and room
        // for both. A debug build's larger data can grow it a little while the instance starts.
        expect(instance.memoryBytes).toBeGreaterThanOrEqual(128 * 64 * 1024);
        expect(instance.memoryBytes).toBeLessThanOrEqual(16 * 1024 * 1024);
        const bundler = new (instanceExports(instance).BindingBundler)();
        try {
          const result = await bundler.generate({
            inputOptions: {
              input: [{ import: 'virtual:0' }],
              plugins: [
                {
                  name: 'workerd-memory-floor',
                  hookUsage: 11,
                  resolveId(_ctx, id) {
                    if (id.startsWith('virtual:')) return { id };
                  },
                  load(_ctx, _moduleIdx, id) {
                    if (!id.startsWith('virtual:')) return;
                    const index = Number(id.slice('virtual:'.length));
                    return index + 1 < moduleCount
                      ? {
                          code: `import value from 'virtual:${index + 1}'; export default value + ${index};`,
                        }
                      : { code: 'export default 1' };
                  },
                },
              ],
              cwd: '/',
              logLevel: 0,
              onLog() {},
            },
            outputOptions: { format: 'es', plugins: [] },
          });
          if ('isBindingErrors' in result) {
            throw new Error(JSON.stringify(result.errors));
          }
          expect(result.chunks.length + result.assets.length).toBe(1);
          expect(instance.memoryBytes).toBeLessThanOrEqual(128 * 1024 * 1024);
        } finally {
          try {
            await bundler.close();
          } finally {
            await instance.dispose();
          }
        }
        expect(instance.disposed).toBe(true);
      }
    },
  );

  test('accepts Buffer asset inputs without a Buffer global', async () => {
    const module = await WebAssembly.compile(await readFile(wasmPath));
    vi.stubGlobal('Buffer', undefined);

    let instance: Awaited<ReturnType<typeof createInstance>> | undefined;
    try {
      instance = await createInstance(module);
      const bundler = new (instanceExports(instance).BindingBundler)();
      try {
        const result = await bundler.generate({
          inputOptions: {
            input: [{ import: 'virtual:entry' }],
            plugins: [
              {
                name: 'binary-asset',
                hookUsage: 11,
                buildStart(ctx) {
                  ctx!.emitFile({
                    fileName: 'asset.bin',
                    source: { inner: NodeBuffer.from([0, 1, 255]) },
                  });
                },
                resolveId(_ctx, id) {
                  if (id === 'virtual:entry') return { id };
                },
                load(_ctx, _moduleIdx, id) {
                  if (id === 'virtual:entry') return { code: 'export default 1' };
                },
              },
            ],
            cwd: '/',
            logLevel: 0,
            onLog() {},
          },
          outputOptions: {
            format: 'es',
            plugins: [],
          },
        });
        if ('isBindingErrors' in result) {
          throw new Error(JSON.stringify(result.errors));
        }

        const source = result.assets[0].getSource().inner;
        expect(globalThis.Buffer).toBeUndefined();
        expect(source.constructor).toBe(Uint8Array);
        if (!(source instanceof Uint8Array)) throw new TypeError('Expected a binary asset');
        expect(Array.from(source)).toEqual([0, 1, 255]);
      } finally {
        await bundler.close();
      }
    } finally {
      await instance?.dispose();
      vi.unstubAllGlobals();
    }
  });

  test('does not retain Node beforeExit listeners after managed disposal', async () => {
    const module = await WebAssembly.compile(await readFile(wasmPath));
    const before = process.rawListeners('beforeExit').length;

    for (let index = 0; index < 3; index += 1) {
      const instance = await createInstance(module);
      await instance.dispose();
    }

    expect(process.rawListeners('beforeExit')).toHaveLength(before);
  });

  test('skips deferred emnapi TSFN drains after managed disposal', { timeout: 30_000 }, () => {
    const tsxLoaderUrl = pathToFileURL(createRequire(import.meta.url).resolve('tsx')).href;
    const child = spawnSync(
      process.execPath,
      [
        '--import',
        tsxLoaderUrl,
        '--input-type=module',
        '--eval',
        `
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'

// Loaded before setImmediate is stubbed: tsx schedules its own cache write
// with setImmediate(...).unref() when it transforms the module.
const { createInstance, instanceExports } = await import(${JSON.stringify(managedInstancePath.href)})

const realSetImmediate = globalThis.setImmediate
const immediateQueue = []
globalThis.setImmediate = (callback, ...args) => {
  immediateQueue.push(() => callback(...args))
  return immediateQueue.length
}

try {
  const module = await WebAssembly.compile(
    await readFile(${JSON.stringify(wasmPath)}),
  )
  const instance = await createInstance(module)
  assert.equal(immediateQueue.length, 0)

  // A raw generate() outside build() is not counted, so dispose() goes ahead
  // while this one native future stays queued.
  const bundler = new (instanceExports(instance).BindingBundler)()
  const pendingBuild = bundler.generate({
    inputOptions: {
      input: [{ import: '/missing.js' }],
      plugins: [],
      cwd: '/',
      logLevel: 0,
      onLog() {},
    },
    outputOptions: { format: 'es', plugins: [] },
  })
  pendingBuild.catch(() => {})
  assert.equal(immediateQueue.length, 1)
  const outerTurn = immediateQueue.shift()

  // Disposal is asynchronous and its settlement drain schedules real
  // event-loop turns onto the stubbed queue, so pump that queue in FIFO order
  // until dispose() settles. The outer TSFN turn stays held back: it was
  // accepted before disposal started and is what queues the nested drain.
  const disposal = instance.dispose()
  let disposalSettled = false
  let disposalError
  disposal.then(
    () => {
      disposalSettled = true
    },
    (error) => {
      disposalSettled = true
      disposalError = error
    },
  )
  for (let pumped = 0; !disposalSettled; pumped += 1) {
    assert.ok(pumped < 1000, 'managed disposal did not settle')
    if (immediateQueue.length > 0) {
      immediateQueue.shift()()
    }
    await new Promise((resolve) => realSetImmediate(resolve))
  }
  if (disposalError) throw disposalError
  assert.equal(instance.disposed, true)
  const cleanupTurnCount = immediateQueue.length

  // The outer TSFN turn was already accepted, so it observes the function as
  // live and queues the nested drain behind finalization.
  outerTurn()
  assert.equal(immediateQueue.length, cleanupTurnCount + 1)
  const nestedTurn = immediateQueue.pop()
  let cleanupRuns = 0
  while (immediateQueue.length > 0) {
    assert.ok(cleanupRuns++ < 100)
    immediateQueue.shift()()
  }

  const originalExchange = Atomics.exchange
  let postFinalizeExchanges = 0
  Atomics.exchange = (...args) => {
    postFinalizeExchanges += 1
    return Reflect.apply(originalExchange, Atomics, args)
  }
  try {
    nestedTurn()
  } finally {
    Atomics.exchange = originalExchange
  }
  assert.equal(postFinalizeExchanges, 0)
  console.log('deferred TSFN drain skipped after managed disposal')
} finally {
  globalThis.setImmediate = realSetImmediate
}
`,
      ],
      {
        encoding: 'utf8',
        timeout: 20_000,
      },
    );

    expect(child.error).toBeUndefined();
    expect(child.signal).toBeNull();
    expect(child.status, child.stderr || child.stdout).toBe(0);
    expect(child.stdout).toContain('deferred TSFN drain skipped after managed disposal');
  });
});

// Through the built dist workerd entry: real wasm instance, real pipeline.
interface VirtualGraph {
  files: Map<string, string>;
  plugin: () => {
    name: string;
    resolveId: (id: string) => string | undefined;
    load: (id: string) => string | undefined;
  };
}

function makeVirtualGraph(moduleCount: number): VirtualGraph {
  const files = new Map<string, string>();
  files.set('virt:util.js', 'export function greet(name) { return `hello ${name}`; }\n');
  for (let i = 0; i < moduleCount; i++) {
    const next =
      i + 1 < moduleCount
        ? `import { value as next } from 'virt:mod-${i + 1}.js';`
        : 'const next = 1;';
    files.set(
      `virt:mod-${i}.js`,
      [
        next,
        "import { greet } from 'virt:util.js';",
        `export const value = ${i} + next;`,
        `export const label_${i} = greet('mod-${i}');`,
      ].join('\n'),
    );
  }
  files.set(
    'virt:entry.js',
    [
      "import { value, label_0 } from 'virt:mod-0.js';",
      'export const total = value;',
      'export const banner = label_0;',
    ].join('\n'),
  );
  return {
    files,
    plugin: () => ({
      name: 'virtual-graph',
      resolveId: (id: string) => (files.has(id) ? id : undefined),
      load: (id: string) => files.get(id),
    }),
  };
}

async function loadDistWorkerd(): Promise<{
  workerd: typeof sourceWorkerd;
  wasmModule: WebAssembly.Module;
}> {
  const workerd = (await import(distWorkerdPath)) as typeof sourceWorkerd;
  const wasmModule = await WebAssembly.compile(await readFile(distWasmPath));
  return { workerd, wasmModule };
}

describe('workerd build() against the built dist', () => {
  test('builds a multi-module graph with rollup-style plugins on a caller-owned instance', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(20);
    const logs: string[] = [];
    const instance = await workerd.createInstance(wasmModule);
    try {
      const result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [
          {
            ...graph.plugin(),
            buildStart() {
              // Rollup-style context API must reach onLog.
              (this as { warn: (message: string) => void }).warn('buildStart ran');
            },
          },
        ],
        onLog: (level, log) => {
          logs.push(`${level}:${(log as { message: string }).message}`);
        },
        output: { format: 'esm' },
      });
      expect(result.output).toHaveLength(1);
      const chunk = result.output[0];
      expect(chunk.type).toBe('chunk');
      expect(chunk.fileName).toBe('virt_entry.js');
      // The result holds no binding wrapper of the instance.
      expect((chunk as unknown as { bindingChunk?: unknown }).bindingChunk).toBeUndefined();
      if (chunk.type === 'chunk') {
        expect(chunk.code).toContain('hello ${name}');
        expect(chunk.code).toContain('total');
      }
      expect(logs).toContain('warn:buildStart ran');
    } finally {
      // Must succeed right away: the settled build released the instance.
      await instance.dispose();
    }
    expect(instance.disposed).toBe(true);
  }, 180_000);

  test('concurrent builds share one instance, which no other instance or dispose() can take', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(5);
    const instanceA = await workerd.createInstance(wasmModule);
    const instanceB = await workerd.createInstance(wasmModule);
    let release!: () => void;
    const parked = new Promise<void>((resolve) => {
      release = resolve;
    });
    let entered!: () => void;
    const enteredLoad = new Promise<void>((resolve) => {
      entered = resolve;
    });
    const holdPlugin = {
      name: 'hold-load',
      load: async (id: string) => {
        if (id !== 'virt:util.js') return undefined;
        entered();
        await parked;
        return graph.files.get(id);
      },
    };
    try {
      const slow = workerd.build({
        instance: instanceA,
        input: 'virt:entry.js',
        plugins: [holdPlugin, graph.plugin()],
      });
      slow.catch(() => {});
      await enteredLoad;
      const fast = workerd.build({
        instance: instanceA,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
        output: { format: 'cjs' },
      });

      await expect(instanceA.dispose()).rejects.toThrow(
        'Cannot dispose this workerd Rolldown instance with 2 active binding operations; ' +
          'await active operations and close every binding object first',
      );
      await expect(
        workerd.build({ instance: instanceB, input: 'virt:entry.js', plugins: [graph.plugin()] }),
      ).rejects.toThrow(/Another workerd Rolldown instance is currently active/);

      const fastResult = await fast;
      if (fastResult.output[0].type === 'chunk') {
        expect(fastResult.output[0].code).toContain('exports');
      }
      release();
      expect((await slow).output[0].fileName).toBe('virt_entry.js');

      const other = await workerd.build({
        instance: instanceB,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
      });
      expect(other.output[0].type).toBe('chunk');
      await instanceA.dispose();
      expect(instanceA.memoryBytes).toBe(0);
      await expect(
        workerd.build({ instance: instanceA, input: 'virt:entry.js', plugins: [graph.plugin()] }),
      ).rejects.toThrow('This workerd Rolldown instance has been disposed');
    } finally {
      release();
      await instanceA.dispose().catch(() => {});
      await instanceB.dispose();
    }
  }, 180_000);

  // closeBundle runs while the build's bundle is still open, so the instance
  // must stay held until build() settles, not until the hook returns.
  test('a build holds its instance through closeBundle', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    const instanceA = await workerd.createInstance(wasmModule);
    const instanceB = await workerd.createInstance(wasmModule);
    const outcome = (work: Promise<unknown>) =>
      work.then(
        () => 'fulfilled',
        (error: unknown) => (error instanceof Error ? error.message : String(error)),
      );
    try {
      let inHook: { dispose: string; otherBuild: string } | undefined;
      await workerd.build({
        instance: instanceA,
        input: 'virt:entry.js',
        plugins: [
          graph.plugin(),
          {
            name: 'close-bundle-window',
            closeBundle: async () => {
              inHook = {
                dispose: await outcome(instanceA.dispose()),
                otherBuild: await outcome(
                  workerd.build({
                    instance: instanceB,
                    input: 'virt:entry.js',
                    plugins: [graph.plugin()],
                  }),
                ),
              };
            },
          },
        ],
      });
      expect(inHook?.dispose).toMatch(
        /^Cannot dispose this workerd Rolldown instance with 1 active binding operation;/,
      );
      expect(inHook?.otherBuild).toMatch(/Another workerd Rolldown instance is currently active/);
      // Released once build() settled: dispose works and the other instance builds.
      await instanceA.dispose();
      const result = await workerd.build({
        instance: instanceB,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
      });
      expect(result.output[0].type).toBe('chunk');
    } finally {
      await instanceA.dispose().catch(() => {});
      await instanceB.dispose();
    }
  }, 180_000);

  test('a failed build rejects and leaves the instance to build again and dispose', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    const instance = await workerd.createInstance(wasmModule);
    try {
      await expect(
        workerd.build({ instance, input: 'virt:missing.js', plugins: [graph.plugin()] }),
      ).rejects.toThrow(/virt:missing\.js/);
      const result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
      });
      expect(result.output[0].type).toBe('chunk');
    } finally {
      await instance.dispose();
    }
    expect(instance.disposed).toBe(true);
  }, 180_000);

  // Before the trap guard such a build never settled and pinned its instance.
  test('a trap fails every build on its instance, which is never used again but disposes', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    // 2 MiB above the initial 8 MiB: the oversized module cannot fit, so Rust
    // aborts on out-of-memory, a wasm trap.
    const instance = await workerd.createInstance(wasmModule, { maximumMemoryPages: 160 });
    const oversized = Array.from({ length: 100_000 }, (_, i) => `export const v${i} = ${i};`);
    let release!: () => void;
    const parked = new Promise<void>((resolve) => {
      release = resolve;
    });
    let entered!: () => void;
    const enteredLoad = new Promise<void>((resolve) => {
      entered = resolve;
    });
    try {
      const parkedBuild = workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [
          {
            name: 'hold-load',
            load: async (id: string) => {
              if (id !== 'virt:util.js') return undefined;
              entered();
              await parked;
              return graph.files.get(id);
            },
          },
          graph.plugin(),
        ],
      });
      parkedBuild.catch(() => {});
      await enteredLoad;
      const oversizedBuild = workerd.build({
        instance,
        input: 'virt:big.js',
        plugins: [
          {
            name: 'oversized',
            resolveId: (id: string) => (id === 'virt:big.js' ? id : undefined),
            load: (id: string) => (id === 'virt:big.js' ? oversized.join('\n') : undefined),
          },
        ],
      });
      const outcome = await Promise.race([
        oversizedBuild.then(
          () => 'fulfilled',
          (error: unknown) => error,
        ),
        new Promise((resolve) => setTimeout(() => resolve('still pending after 30 s'), 30_000)),
      ]);
      expect(outcome).toBeInstanceOf(Error);
      const error = outcome as Error;
      expect(error.message).toMatch(
        /^The workerd Rolldown instance ran out of memory: allocating \d+ bytes failed with [\d.]+ MiB of Wasm memory in use \(maximum 10 MiB\)\. It cannot be used again: dispose\(\) it and create a new instance\.$/,
      );
      expect(error.cause).toBeInstanceOf(WebAssembly.RuntimeError);
      expect(instance.broken).toBe(true);
      // The other build was running on the same instance.
      await expect(parkedBuild).rejects.toBe(error);
      release();
      await expect(
        workerd.build({ instance, input: 'virt:entry.js', plugins: [graph.plugin()] }),
      ).rejects.toBe(error);
      await expect(workerd.transform('a.ts', 'let a: number = 1', { instance })).rejects.toBe(
        error,
      );
      await instance.dispose();
      expect(instance.disposed).toBe(true);
      expect(instance.memoryBytes).toBe(0);
    } finally {
      release();
      await instance.dispose().catch(() => {});
    }
    const fresh = await workerd.createInstance(wasmModule);
    try {
      const result = await workerd.build({
        instance: fresh,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
      });
      expect(result.output[0].type).toBe('chunk');
    } finally {
      await fresh.dispose();
    }
  }, 180_000);

  test('a trap inside a synchronous call rejects that call and breaks the instance', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const instance = await workerd.createInstance(wasmModule);
    // Deep enough to overflow the stack while parsing.
    const depth = 200_000;
    try {
      const error = await workerd
        .transform('deep.js', `export const x = ${'['.repeat(depth)}${']'.repeat(depth)};\n`, {
          instance,
        })
        .then(
          () => undefined,
          (reason: unknown) => reason as Error,
        );
      expect(error?.message).toMatch(
        /^The workerd Rolldown instance crashed \((RangeError|RuntimeError): [^)]+\) with [\d.]+ MiB of Wasm memory in use \(maximum 4096 MiB\)\. It cannot be used again: dispose\(\) it and create a new instance\.$/,
      );
      expect(instance.broken).toBe(true);
      await expect(workerd.minify('a.js', 'let a', { instance })).rejects.toBe(error);
    } finally {
      await instance.dispose();
    }
    expect(instance.disposed).toBe(true);
  }, 180_000);

  // The binding wrappers' methods close over their instance's emnapi env, so a
  // result that kept them would keep the disposed instance's Memory alive.
  test('a result kept past dispose() holds no binding wrapper and stays readable', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    const instance = await workerd.createInstance(wasmModule);
    let result: Awaited<ReturnType<typeof workerd.build>>;
    try {
      result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [
          graph.plugin(),
          {
            name: 'emit-assets',
            generateBundle() {
              const context = this as { emitFile: (file: object) => string };
              context.emitFile({
                type: 'asset',
                fileName: 'bin.dat',
                source: new Uint8Array([1, 2, 3, 4]),
              });
              context.emitFile({ type: 'asset', fileName: 'note.txt', source: 'text asset' });
            },
          },
        ],
        output: { sourcemap: true },
      });
    } finally {
      await instance.dispose();
    }

    expect((result as unknown as { bindingOutputs?: unknown }).bindingOutputs).toBeUndefined();
    const chunks = result.output.filter((item) => item.type === 'chunk');
    const assets = result.output.filter((item) => item.type === 'asset');
    expect(chunks).toHaveLength(1);
    expect(assets.map((asset) => asset.fileName)).toEqual(
      expect.arrayContaining(['bin.dat', 'note.txt']),
    );
    for (const item of result.output) {
      const fields = item as unknown as Record<string, unknown>;
      expect(item.type === 'chunk' ? fields.bindingChunk : fields.bindingAsset).toBeUndefined();
      // Every public field is cached and still readable.
      for (const key of Object.keys(item)) expect(() => fields[key]).not.toThrow();
    }
    expect(Object.keys(chunks[0])).toEqual(
      expect.arrayContaining([
        'fileName',
        'name',
        'exports',
        'isEntry',
        'facadeModuleId',
        'isDynamicEntry',
        'sourcemapFileName',
        'preliminaryFileName',
        'code',
        'modules',
        'imports',
        'dynamicImports',
        'moduleIds',
        'map',
      ]),
    );
    const [chunk] = chunks;
    if (chunk.type === 'chunk') {
      expect(chunk.code).toContain('hello ${name}');
      expect(chunk.map?.mappings).toBeTruthy();
      expect(Object.keys(chunk.modules)).toContain('virt:entry.js');
      expect(chunk.modules['virt:entry.js'].renderedLength).toBeGreaterThan(0);
    }
    const bin = assets.find((asset) => asset.fileName === 'bin.dat');
    expect(bin?.source).toEqual(new Uint8Array([1, 2, 3, 4]));
    expect(assets.find((asset) => asset.fileName === 'note.txt')?.source).toBe('text asset');
  }, 180_000);

  // workerd may not collect garbage between requests, and Wasm memory never shrinks. The child
  // keeps every object that a FinalizationRegistry watches, so no finalizer can free Wasm memory.
  test('repeated builds reuse the Wasm memory of the first ones without any GC', () => {
    const child = spawnSync(
      process.execPath,
      [
        '--input-type=module',
        '--eval',
        `
import { readFile } from 'node:fs/promises'

const kept = []
globalThis.FinalizationRegistry = class extends FinalizationRegistry {
  register(target, ...rest) {
    kept.push(target)
    return super.register(target, ...rest)
  }
}

const workerd = await import(${JSON.stringify(pathToFileURL(distWorkerdPath).href)})
const wasmModule = await WebAssembly.compile(await readFile(${JSON.stringify(distWasmPath)}))
const files = new Map()
for (let i = 0; i < 100; i++) {
  const body = Array.from({ length: 20 }, (_, j) =>
    'export function f' + j + '(items) { let total = ' + i + '; for (const item of items) { total += item.value * ' + j + '; } return { total, label: "module ' + i + ' function ' + j + '" }; }',
  ).join('\\n')
  const next = i + 1 < 100 ? "export * from './m" + (i + 1) + ".js';\\n" : ''
  files.set('/m' + i + '.js', next + body.replaceAll('export function f', 'export function m' + i + '_f'))
}
const vfs = {
  name: 'vfs',
  resolveId: (source, importer) =>
    source === '/m0.js' ? source : importer && files.has('/' + source.slice(2)) ? '/' + source.slice(2) : null,
  load: (id) => files.get(id) ?? null,
}
const instance = await workerd.createInstance(wasmModule)
const memory = []
for (let i = 0; i < 6; i++) {
  const { output } = await workerd.build({
    instance,
    input: '/m0.js',
    plugins: [vfs],
    output: { minify: true, sourcemap: true },
  })
  if (!output[0].code.includes('module 99 function 19')) throw new Error('incomplete output')
  memory.push(instance.memoryBytes)
}
await instance.dispose()
console.log(JSON.stringify(memory))
`,
      ],
      { encoding: 'utf8', timeout: 170_000 },
    );
    expect(child.stderr).toBe('');
    expect(child.status).toBe(0);
    const memory: number[] = JSON.parse(child.stdout);
    expect(memory).toHaveLength(6);
    // Before each build freed its data at the end, the memory grew by several MiB per build.
    expect(memory[5] - memory[1]).toBeLessThanOrEqual(1024 * 1024);
  }, 180_000);

  test('a plugin context kept from a finished build throws a clear error', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    const instance = await workerd.createInstance(wasmModule);
    let kept: Pick<PluginContext, 'getModuleIds' | 'getModuleInfo' | 'resolve'> | undefined;
    try {
      await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [
          {
            name: 'keep-context',
            buildStart() {
              kept = {
                getModuleIds: this.getModuleIds.bind(this),
                getModuleInfo: this.getModuleInfo.bind(this),
                resolve: this.resolve.bind(this),
              };
            },
          },
          graph.plugin(),
        ],
      });
      const finished =
        'This plugin context or build data can no longer be used because its build has finished';
      expect(() => kept!.getModuleIds()).toThrow(finished);
      expect(() => kept!.getModuleInfo('virt:entry.js')).toThrow(finished);
      await expect(kept!.resolve('virt:entry.js')).rejects.toThrow(finished);
      // A new build on the same instance is not affected.
      const result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
      });
      expect(result.output[0].type).toBe('chunk');
    } finally {
      await instance.dispose();
    }
  }, 180_000);
});

describe('workerd output ownership against the built dist', () => {
  test('chunk.modules stays fully readable after its instance is disposed', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(10);
    const instance = await workerd.createInstance(wasmModule);
    let result: Awaited<ReturnType<typeof workerd.build>>;
    try {
      result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [graph.plugin()],
        output: { format: 'esm' },
      });
    } finally {
      await instance.dispose();
    }

    const chunk = result.output[0] as OutputChunk;
    expect(chunk.type).toBe('chunk');
    // The instance is already disposed; every field of every module must be
    // JS-owned plain data, not a live call into the native side.
    const ids = Object.keys(chunk.modules);
    expect(ids.length).toBeGreaterThan(0);
    let renderedCode = '';
    for (const id of ids) {
      const rendered = chunk.modules[id];
      const code = rendered.code;
      expect(code === null || typeof code === 'string').toBe(true);
      renderedCode += code ?? '';
      expect(rendered.renderedLength).toBe(code?.length ?? 0);
      expect(Array.isArray(rendered.renderedExports)).toBe(true);
    }
    expect(renderedCode).toContain('hello ${name}');
    const utilModule = chunk.modules['virt:util.js'];
    expect(utilModule).toBeDefined();
    expect(utilModule.renderedExports).toContain('greet');
  }, 180_000);

  test('generateBundle mutations apply and rebuilds on one instance work', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(5);
    const instance = await workerd.createInstance(wasmModule);
    try {
      const seenBundleKeys: string[][] = [];
      let stashedChunk: OutputChunk | undefined;
      const hook = {
        name: 'gb-probe',
        generateBundle(_options: unknown, bundle: Record<string, unknown>) {
          const keys = Object.keys(bundle);
          seenBundleKeys.push(keys);
          const chunk = bundle[keys[0]] as OutputChunk & { code: string };
          chunk.code = `${chunk.code}\n// stamped-by-generate-bundle`;
          // Model a plugin stashing the bundle object past the hook.
          stashedChunk = chunk;
        },
      };

      const first = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [graph.plugin(), hook],
        output: { format: 'esm' },
      });
      const firstChunk = first.output[0] as OutputChunk;
      expect(firstChunk.code).toContain('// stamped-by-generate-bundle');

      // A kept chunk keeps what the hook read or wrote. `modules`, which nothing read during the
      // hook, needs data that ended with the build: the hook changed the chunk, so the output has
      // a new one, and the workerd build moved the outputs out to plain data.
      expect(stashedChunk).toBeDefined();
      expect(stashedChunk!.code).toContain('// stamped-by-generate-bundle');
      expect(() => stashedChunk!.modules).toThrow(
        'This plugin context or build data can no longer be used because its build has finished',
      );

      // A rebuild on the same instance must invoke the hook with a fresh,
      // readable copy.
      const second = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [graph.plugin(), hook],
        output: { format: 'esm' },
      });
      const secondChunk = second.output[0] as OutputChunk;
      expect(secondChunk.code).toContain('// stamped-by-generate-bundle');
      expect(seenBundleKeys).toHaveLength(2);
      expect(seenBundleKeys[1]).toEqual(seenBundleKeys[0]);
    } finally {
      await instance.dispose();
    }
  }, 180_000);

  test('re-emitting a returned binary asset copies its JavaScript bytes', async () => {
    const { workerd, wasmModule } = await loadDistWorkerd();
    const graph = makeVirtualGraph(3);
    const instance = await workerd.createInstance(wasmModule);
    const size = 64 * 1024;
    const makePattern = (seed: number) => {
      const bytes = new Uint8Array(size);
      for (let i = 0; i < size; i++) bytes[i] = (i * 7 + seed) & 0xff;
      return bytes;
    };
    const buildEmitting = async (source: Uint8Array) => {
      const result = await workerd.build({
        instance,
        input: 'virt:entry.js',
        plugins: [
          graph.plugin(),
          {
            name: 'emit-binary-asset',
            generateBundle() {
              this.emitFile({ type: 'asset', fileName: 'blob.bin', source });
            },
          },
        ],
      });
      const asset = result.output.find(
        (item) => item.type === 'asset' && item.fileName === 'blob.bin',
      );
      return (asset as { source: Uint8Array }).source;
    };

    try {
      const original = makePattern(0);
      const emitted = await buildEmitting(original);
      expect(Uint8Array.from(emitted)).toStrictEqual(original);

      // The returned array must carry its own JavaScript bytes: a re-emit through
      // the original native address would read freed (by now reused) memory.
      const reemitted = await buildEmitting(emitted);
      expect(Uint8Array.from(reemitted)).toStrictEqual(original);

      for (let i = 1; i <= 2; i++) await buildEmitting(makePattern(i * 13));
      const afterChurn = await buildEmitting(emitted);
      expect(Uint8Array.from(afterChurn)).toStrictEqual(original);
    } finally {
      await instance.dispose();
    }
  }, 180_000);
});
