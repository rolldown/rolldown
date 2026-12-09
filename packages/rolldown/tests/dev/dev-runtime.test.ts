import { getDevWatchOptionsForCi } from '@rolldown/test-dev-server';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

import { RUNTIME_MODULE_ID } from 'rolldown';
import { dev } from 'rolldown/experimental';
import { expect, test, vi } from 'vitest';

async function createRuntime() {
  const runtimeUrl = import.meta.resolve('rolldown/experimental/runtime');
  const { DevRuntime, MissingFactoryError } = await import(runtimeUrl);
  return { runtime: new DevRuntime('test-client') as any, MissingFactoryError };
}

test('the standalone runtime uses the canonical runtime helpers', async () => {
  const { runtime } = await createRuntime();
  const commonJsModule = { value: 1 };

  expect(runtime.__toESM(commonJsModule).default).toBe(commonJsModule);
  const esmModule = runtime.__toCommonJS({ default: commonJsModule });
  expect(esmModule.__esModule).toBe(true);
  expect(esmModule.default).toBe(commonJsModule);
  expect(runtime.__exportAll({ value: () => 1 }).value).toBe(1);
  const reExportTarget: Record<string, unknown> = {};
  runtime.__reExport(reExportTarget, { value: 2 });
  expect(reExportTarget.value).toBe(2);
});

test('the runtime entry exports only the runtime classes', async () => {
  const runtimeModule = await import(import.meta.resolve('rolldown/experimental/runtime'));
  expect(Object.keys(runtimeModule).sort()).toStrictEqual(['DevRuntime', 'MissingFactoryError']);
});

// Vite serves this file to the browser as is.
test('the runtime entry is a single file with no imports', () => {
  const entryUrl = new URL(import.meta.resolve('rolldown/experimental/runtime'));
  expect(entryUrl.pathname.endsWith('/experimental-runtime.mjs')).toBe(true);

  const source = fs.readFileSync(entryUrl, 'utf8');
  expect(source).not.toMatch(/^\s*import\b/m);
  expect(source).not.toMatch(/\bfrom\s*['"]/);
});

test('the package emits no other runtime source file', () => {
  const distDir = new URL('.', import.meta.resolve('rolldown/experimental/runtime'));
  const runtimeFiles = fs
    .readdirSync(distDir)
    .filter((name) => name.includes('runtime') && name.endsWith('.mjs'));

  expect(runtimeFiles).toStrictEqual(['experimental-runtime.mjs']);
});

// The HMR plugin's `transform` hook appends the runtime before oxc prints it again, so the
// exact source is only visible to a later `transform` hook, not in the output.
test(
  'devMode injects the common runtime and the default client as their exact source',
  {
    timeout: 60_000,
  },
  async ({ onTestFinished }) => {
    const dir = path.join(
      import.meta.dirname,
      'temp',
      `default-runtime-${crypto.randomUUID().slice(0, 8)}`,
    );
    fs.mkdirSync(dir, { recursive: true });
    const input = path.join(dir, 'main.js');
    fs.writeFileSync(input, 'console.log(1);\n');

    let runtimeModuleCode: string | undefined;
    const engine = await dev(
      {
        input,
        experimental: { devMode: { host: 'example.test', port: 1234 } },
        plugins: [
          {
            name: 'capture-runtime-module',
            transform(code, id) {
              if (id === RUNTIME_MODULE_ID) runtimeModuleCode = code;
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      { watch: getDevWatchOptionsForCi() },
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    engine.run().catch(() => {});
    await engine.ensureCurrentBuildFinish();

    const read = (file: string) =>
      fs.readFileSync(
        new URL(`../../../../crates/rolldown_plugin_hmr/src/runtime/${file}`, import.meta.url),
        'utf8',
      );
    const expected = `${read('runtime-extra-dev-common.js')}\n${read(
      'runtime-extra-dev-default.js',
    )}`.replaceAll('$ADDR', 'example.test:1234');
    expect(runtimeModuleCode?.endsWith(expected)).toBe(true);
    expect(runtimeModuleCode?.split('class DevRuntime')).toHaveLength(2);
  },
);

/** Runs the default client as a page would, with `now` as the time. */
function loadDefaultClient(storage: Map<string, string>, now: number) {
  const read = (file: string) =>
    fs.readFileSync(new URL(`../../../../crates/${file}`, import.meta.url), 'utf8');
  // Without `export`, the files run as one script.
  const source = [
    'rolldown/src/runtime/runtime-base.js',
    'rolldown_plugin_hmr/src/runtime/runtime-extra-dev-common.js',
    'rolldown_plugin_hmr/src/runtime/runtime-extra-dev-default.js',
  ]
    .map(read)
    .join('\n')
    .replaceAll('$ADDR', 'example.test:1234')
    .replace(/^export /gm, '');
  const page = {
    location: { reload: vi.fn() },
    console: { log() {}, debug() {}, warn: vi.fn() },
    sessionStorage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
    },
    WebSocket: class {},
    crypto: { randomUUID: () => 'client' },
    URL,
    Date: { now: () => now },
  } as Record<string, any>;
  vm.runInNewContext(source, page);
  return page;
}

test('the default client leaves out the generation it does not know', () => {
  const { __rolldown_runtime__: runtime } = loadDefaultClient(new Map(), 0);
  expect(runtime.encodeHave(new Set())).not.toContain('g=');
});

test('the default client does not reload again for the same reason right after a reload', () => {
  const storage = new Map<string, string>();
  const reason = 'generation 0 is too old to catch up';

  const first = loadDefaultClient(storage, 10_000);
  first.__rolldown_runtime__.reloadNeeded(reason);
  expect(first.location.reload).toHaveBeenCalledTimes(1);

  // The reloaded page gets the same answer: it waits for the next push instead.
  const second = loadDefaultClient(storage, 11_000);
  second.__rolldown_runtime__.reloadNeeded(reason);
  expect(second.location.reload).not.toHaveBeenCalled();
  expect(second.console.warn).toHaveBeenCalledTimes(1);

  const otherReason = loadDefaultClient(storage, 11_000);
  otherReason.__rolldown_runtime__.reloadNeeded('the client belongs to another dev engine');
  expect(otherReason.location.reload).toHaveBeenCalledTimes(1);

  const later = loadDefaultClient(storage, 30_000);
  later.__rolldown_runtime__.reloadNeeded(reason);
  expect(later.location.reload).toHaveBeenCalledTimes(1);
});

test('registerGraph maintains static + dynamic reverse indexes; getImporters unions them', async () => {
  const { runtime } = await createRuntime();

  // app → foo (static edge), app ⇢ lazy (dynamic import() edge)
  runtime.registerGraph({
    ids: ['app.js', 'foo.js', 'lazy.js'],
    localCount: 3,
    edges: [[1], [], []],
    dynamicEdges: { 0: [2] },
  });
  expect(runtime.getImporters('foo.js')).toEqual(['app.js']);
  // the dynamic importer is returned too — the client-side dynamic-import HMR feature
  expect(runtime.getImporters('lazy.js')).toEqual(['app.js']);
  expect(runtime.getImporters('app.js')).toEqual([]);

  // re-carrying app: last-write-wins drops the old foo/lazy edges; a target imported
  // both statically and dynamically by app appears once (the union is deduped)
  runtime.registerGraph({
    ids: ['app.js', 'both.js'],
    localCount: 2,
    edges: [[1], []],
    dynamicEdges: { 0: [1] },
  });
  expect(runtime.getImporters('foo.js')).toEqual([]);
  expect(runtime.getImporters('lazy.js')).toEqual([]);
  expect(runtime.getImporters('both.js')).toEqual(['app.js']);

  // a re-carried row with no `dynamicEdges` entry has no dynamic edges
  runtime.registerGraph({
    ids: ['app.js'],
    localCount: 1,
    edges: [[]],
  });
  expect(runtime.getImporters('both.js')).toEqual([]);
});

test('registerGraph keeps the entry flag of each row it carries', async () => {
  const { runtime } = await createRuntime();

  // `foo.js` is a foreign target here, so this payload says nothing about it
  runtime.registerGraph({
    ids: ['main.js', 'app.js', 'foo.js'],
    localCount: 2,
    edges: [[1], [2]],
    entries: [0],
  });
  expect(runtime.isEntry('main.js')).toBe(true);
  expect(runtime.isEntry('app.js')).toBe(false);
  expect(runtime.isEntry('foo.js')).toBe(false);

  runtime.registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]] });
  expect(runtime.isEntry('main.js')).toBe(true);

  runtime.registerGraph({ ids: ['main.js', 'app.js'], localCount: 2, edges: [[1], []] });
  expect(runtime.isEntry('main.js')).toBe(false);

  runtime.registerGraph({ ids: ['main.js'], localCount: 1, edges: [[]], entries: [0] });
  runtime.removeModuleCache('main.js');
  expect(runtime.isEntry('main.js')).toBe(true);

  // a late row from an older payload does not change the flag
  runtime.beginPayload(2).registerGraph({
    ids: ['main.js'],
    localCount: 1,
    edges: [[]],
    entries: [0],
  });
  runtime.beginPayload(1).registerGraph({ ids: ['main.js'], localCount: 1, edges: [[]] });
  expect(runtime.isEntry('main.js')).toBe(true);
});

test('registerGraph keeps the export names each static edge imports', async () => {
  const { runtime } = await createRuntime();

  // app → named (imports `a`, `default`), app → effect (side-effect only), app ⇢ lazy
  runtime.registerGraph({
    ids: ['app.js', 'named.js', 'effect.js', 'lazy.js'],
    localCount: 4,
    edges: [[1, 2], [], [], []],
    bindings: { 0: [['a', 'default'], []] },
    dynamicEdges: { 0: [3] },
  });
  expect(runtime.getImportedBindings('app.js', 'named.js')).toEqual(['a', 'default']);
  expect(runtime.getImportedBindings('app.js', 'effect.js')).toEqual([]);
  // a dynamic import() reads the whole namespace
  expect(runtime.getImportedBindings('app.js', 'lazy.js')).toEqual(['*']);
  expect(runtime.getImportedBindings('app.js', 'missing.js')).toBeUndefined();

  // a static edge and a dynamic import() to the same module: the import() reads everything
  runtime.registerGraph({
    ids: ['both.js', 'dep.js'],
    localCount: 2,
    edges: [[1], []],
    bindings: { 0: [['a']] },
    dynamicEdges: { 0: [1] },
  });
  expect(runtime.getImportedBindings('both.js', 'dep.js')).toEqual(['a', '*']);
  runtime.registerGraph({
    ids: ['both.js', 'dep.js'],
    localCount: 2,
    edges: [[1], []],
    bindings: { 0: [['*', 'a']] },
    dynamicEdges: { 0: [1] },
  });
  expect(runtime.getImportedBindings('both.js', 'dep.js')).toEqual(['*', 'a']);

  // re-carrying a module replaces its names (last write wins)
  runtime.registerGraph({
    ids: ['app.js', 'named.js'],
    localCount: 2,
    edges: [[1], []],
    bindings: { 0: [['b']] },
  });
  expect(runtime.getImportedBindings('app.js', 'named.js')).toEqual(['b']);

  // `null` and missing trailing entries mean "imports everything", and so does a missing row
  runtime.registerGraph({
    ids: ['sparse.js', 'x.js', 'y.js', 'z.js', 'no-row.js'],
    localCount: 5,
    edges: [[1, 2, 3], [], [], [], [1]],
    bindings: { 0: [null, ['a']] },
  });
  expect(runtime.getImportedBindings('sparse.js', 'x.js')).toEqual(['*']);
  expect(runtime.getImportedBindings('sparse.js', 'y.js')).toEqual(['a']);
  expect(runtime.getImportedBindings('sparse.js', 'z.js')).toEqual(['*']);
  expect(runtime.getImportedBindings('no-row.js', 'x.js')).toEqual(['*']);

  // a payload without `bindings` (an older compiler) is read as "imports everything"
  runtime.registerGraph({
    ids: ['old.js', 'dep.js'],
    localCount: 2,
    edges: [[1], []],
  });
  expect(runtime.getImportedBindings('old.js', 'dep.js')).toEqual(['*']);
});

test('initModule is registry-gated and returns the live exports', async () => {
  const { runtime } = await createRuntime();
  const factory = vi.fn((id: string) => {
    runtime.registerModule(id, { exports: { value: 1 } });
  });
  runtime.registerFactory('foo.js', factory);

  expect(runtime.isExecuted('foo.js')).toBe(false);
  expect(runtime.hasFactory('foo.js')).toBe(true);

  expect(runtime.initModule('foo.js')).toEqual({ value: 1 });
  expect(factory).toHaveBeenCalledTimes(1);
  expect(runtime.isExecuted('foo.js')).toBe(true);

  // registered → the factory is skipped, the live exports come back
  expect(runtime.initModule('foo.js')).toEqual({ value: 1 });
  expect(factory).toHaveBeenCalledTimes(1);
});

test('a payload that arrives late does not replace newer factories or graph rows', async () => {
  const { runtime } = await createRuntime();

  // an HMR patch rendered at gen 2 lands first
  const patch = runtime.beginPayload(2);
  patch.registerGraph({ ids: ['foo.js', 'bar.js'], localCount: 1, edges: [[1]] });
  patch.registerFactory('foo.js', (id: string) =>
    runtime.registerModule(id, { exports: { v: 2 } }),
  );

  // a lazy chunk rendered before that edit (gen 1) lands after it
  const late = runtime.beginPayload(1);
  late.registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]] });
  late.registerFactory('foo.js', (id: string) => runtime.registerModule(id, { exports: { v: 1 } }));

  expect(runtime.getImporters('bar.js')).toEqual(['foo.js']);
  expect(runtime.initModule('foo.js')).toEqual({ v: 2 });

  // the same gen replaces (the copies are the same), and so does a newer one
  runtime
    .beginPayload(3)
    .registerFactory('foo.js', (id: string) => runtime.registerModule(id, { exports: { v: 3 } }));
  runtime.removeModuleCache('foo.js');
  expect(runtime.initModule('foo.js')).toEqual({ v: 3 });
});

// Two payloads can carry the same factory text with different rows: `bindings` of a row depend
// on whether an importee calls `acceptExports`. The newer render wins, whatever lands last.
test('the newer of two payloads wins, whatever order they land in', async () => {
  const { runtime } = await createRuntime();

  runtime.beginPayload(5).registerGraph({
    ids: ['x.js', 'y.js'],
    localCount: 1,
    edges: [[1]],
    bindings: { 0: [['a']] },
  });
  runtime.beginPayload(4).registerGraph({ ids: ['x.js', 'y.js'], localCount: 1, edges: [[1]] });
  expect(runtime.getImportedBindings('x.js', 'y.js')).toEqual(['a']);
});

test('gen 0 is a payload gen, and only rows with no gen are full-build rows', async () => {
  const { runtime } = await createRuntime();

  runtime.beginPayload(0).registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]] });
  expect(runtime.rowGens.get('foo.js')).toBe(0);

  runtime.registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]], epoch: 7 });
  expect(runtime.rowGens.has('foo.js')).toBe(false);
  expect(runtime.epoch).toBe(7);
  // payload rows carry no epoch, and the first full-build rows set it only once
  runtime.registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]], epoch: 8 });
  expect(runtime.epoch).toBe(7);
});

test('full-build rows always replace the row and keep the factory floor', async () => {
  const { runtime } = await createRuntime();

  const patch = runtime.beginPayload(2);
  patch.registerGraph({ ids: ['foo.js', 'bar.js'], localCount: 1, edges: [[1]] });
  patch.registerFactory('foo.js', () => {});
  // a full-build chunk calls the runtime's own `registerGraph`, with no gen
  runtime.registerGraph({ ids: ['foo.js'], localCount: 1, edges: [[]] });
  expect(runtime.getImporters('bar.js')).toEqual([]);

  // the full-build row did not lower the floor of the factory
  runtime.factories.delete('foo.js');
  runtime.beginPayload(1).registerFactory('foo.js', () => {});
  expect(runtime.hasFactory('foo.js')).toBe(false);
});

test('initModule throws MissingFactoryError when no factory is mapped', async () => {
  const { runtime, MissingFactoryError } = await createRuntime();
  expect(() => runtime.initModule('nope.js')).toThrow(MissingFactoryError);
  try {
    runtime.initModule('nope.js');
  } catch (err: any) {
    expect(err.id).toBe('nope.js');
  }
});

test('removeModuleCache deletes only the registry entry, fires the hook, and re-arms the factory', async () => {
  const { runtime } = await createRuntime();
  let generation = 0;
  runtime.registerFactory('foo.js', (id: string) => {
    generation += 1;
    runtime.registerModule(id, { exports: { generation } });
  });

  const onModuleCacheRemoval = vi.fn();
  runtime.hooks = { createModuleHotContext: () => ({}), onModuleCacheRemoval };

  expect(runtime.initModule('foo.js')).toEqual({ generation: 1 });
  expect(runtime.isExecuted('foo.js')).toBe(true);

  runtime.removeModuleCache('foo.js');
  expect(onModuleCacheRemoval).toHaveBeenCalledWith('foo.js');
  expect(runtime.isExecuted('foo.js')).toBe(false);
  // factories persist across a module-cache removal
  expect(runtime.hasFactory('foo.js')).toBe(true);

  // re-init re-runs the factory (cache-gated) → fresh generation
  expect(runtime.initModule('foo.js')).toEqual({ generation: 2 });
});

test('a factory that throws mid-body stays registered', async () => {
  const { runtime } = await createRuntime();
  runtime.registerFactory('broken.js', (id: string) => {
    runtime.registerModule(id, { exports: {} });
    throw new Error('boom');
  });

  expect(() => runtime.initModule('broken.js')).toThrow('boom');
  // registration is the first factory statement and nothing un-registers on unwind
  expect(runtime.isExecuted('broken.js')).toBe(true);
});

test('createModuleHotContext delegates to installed hooks', async () => {
  const { runtime } = await createRuntime();
  expect(() => runtime.createModuleHotContext('foo.js')).toThrow();

  const ctx = { accept: () => {} };
  runtime.hooks = { createModuleHotContext: () => ctx, onModuleCacheRemoval: () => {} };
  expect(runtime.createModuleHotContext('foo.js')).toBe(ctx);
});

/**
 * Gives `ids` the numbers `0, 1, …` through a full-build row set, the way a page starts. The
 * server tells the page the generation of its output, because the rows do not carry it.
 */
function registerBuildRows(runtime: any, ids: string[], edges: number[][], gen = 0) {
  runtime.setOutputGeneration(gen);
  runtime.registerGraph({
    ids,
    localCount: ids.length,
    edges,
    nums: ids.map((_, i) => i),
    epoch: 7,
  });
}

/**
 * The numbers of a set in either form: `b` is a bitset in base64url, bit `n` for number `n`;
 * `d` is base64url LEB128 varints of the gaps between the sorted numbers.
 */
function decodeNumSet(value: string): number[] {
  const bytes = Buffer.from(value.slice(1), 'base64url');
  const nums: number[] = [];
  if (value[0] === 'b') {
    bytes.forEach((byte, i) => {
      for (let bit = 0; bit < 8; bit++) {
        if (byte & (1 << bit)) nums.push(i * 8 + bit);
      }
    });
    return nums;
  }
  expect(value[0]).toBe('d');
  let previous = 0;
  for (let at = 0; at < bytes.length;) {
    let gap = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++];
      gap += (byte & 0x7f) * 2 ** shift;
      if (byte < 0x80) break;
    }
    previous += gap;
    nums.push(previous);
  }
  return nums;
}

test('a request names modules by number in the shorter of a bitset and a gap list', async () => {
  const { runtime } = await createRuntime();
  const ids = Array.from({ length: 2000 }, (_, i) => `m${i}.js`);
  registerBuildRows(
    runtime,
    ids,
    ids.map(() => []),
    3,
  );
  for (const i of [0, 3, 8, 17]) runtime.registerModule(ids[i]);
  for (const i of [1999, 1000, 5]) runtime.registerFactory(ids[i], () => {});
  // A module with no number is left out.
  runtime.registerModule('unknown.js');

  const query = new URLSearchParams(runtime.encodeHave(new Set(['m3.js'])));
  expect(query.get('s')).toBe('7');
  expect(query.get('g')).toBe('3');
  // Bit 3 of byte 0. The gap list `03` is as long, and equal length picks the bitset.
  expect(query.get('u')).toBe('bCA');
  // Bits 0 and 17 (byte 0 bit 0, byte 2 bit 1) and 8 (byte 1 bit 0), without the update. The
  // gaps 0, 8, 9 are 3 bytes too.
  expect(query.get('e')).toBe('bAQEC');
  // The gaps 5, 995, 999 are the varints 05 e3 07 e7 07: 5 bytes instead of a 250-byte bitset.
  expect(query.get('f')).toBe('dBeMH5wc');
  expect(decodeNumSet(query.get('f')!)).toEqual([5, 1000, 1999]);
  // A new nonce for every request.
  const nonce = new URLSearchParams(runtime.encodeHave(new Set())).get('n');
  expect(nonce).not.toBe(query.get('n'));
  // An empty set is left out.
  expect(runtime.encodeHave(new Set())).not.toContain('u=');
});

test('markStale drops older factories and keeps a late older payload out', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js'], [[]], 1);
  runtime.beginPayload(1).registerFactory('a.js', () => {});

  runtime.markStale(['a.js'], 2);
  expect(runtime.hasFactory('a.js')).toBe(false);
  expect(runtime.knownGen).toBe(2);

  // A lazy chunk rendered before the update arrives after it.
  runtime.beginPayload(1).registerFactory('a.js', () => {});
  expect(runtime.hasFactory('a.js')).toBe(false);
  runtime.beginPayload(2).registerFactory('a.js', () => {});
  expect(runtime.hasFactory('a.js')).toBe(true);

  // A factory that is already newer stays.
  runtime.markStale(['a.js'], 2);
  expect(runtime.hasFactory('a.js')).toBe(true);
});

/**
 * Holds each pull of `runtime` until the test answers it, and records the URLs that
 * `onPayloadReleased` releases. `pull()` starts a pull and returns its `url`, `run(gen)`, which
 * calls `beginPayload` with the pull's nonce as the prelude does and returns the scope, and
 * `settle(error?)`, which ends the import.
 */
function holdPulls(runtime: any) {
  const pulls: { url: string; settle: (error?: Error) => void }[] = [];
  const released: string[] = [];
  runtime.hooks = {
    createModuleHotContext() {},
    onModuleCacheRemoval() {},
    onPayloadReleased: (url: string) => released.push(url),
  };
  runtime.importPatch = (url: string) =>
    new Promise<void>((resolve, reject) => {
      pulls.push({ url, settle: (error) => (error ? reject(error) : resolve()) });
    });
  /** Starts a pull and waits until it imports its payload. */
  const pull = async () => {
    const count = pulls.length;
    const settled = runtime.pullPatch(new Set()).catch(() => {});
    await vi.waitFor(() => expect(pulls).toHaveLength(count + 1));
    const { url, settle } = pulls[count];
    const nonce = Number(new URLSearchParams(url.split('?')[1]).get('n'));
    return {
      url,
      run: (gen: number) => runtime.beginPayload(gen, nonce),
      settle: async (error?: Error) => {
        settle(error);
        await settled;
      },
    };
  };
  return { pull, released };
}

test('a payload is released once newer payloads replaced every factory it installed', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js', 'b.js'], [[], []], 1);
  const { pull, released } = holdPulls(runtime);

  const first = await pull();
  const firstScope = first.run(1);
  firstScope.registerFactory('a.js', () => {});
  firstScope.registerFactory('b.js', () => {});
  await first.settle();

  const second = await pull();
  second.run(1).registerFactory('a.js', () => {});
  await second.settle();
  // The factory of `b.js` from the first payload is still installed.
  expect(released).toStrictEqual([]);

  const third = await pull();
  third.run(2).registerFactory('b.js', () => {});
  expect(released).toStrictEqual([first.url]);
  await third.settle();
  expect(released).toStrictEqual([first.url]);
  expect(runtime.pulledPayloads.size).toBe(0);
});

test('a payload is not released while one factory it installed is still installed', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js', 'b.js', 'c.js'], [[], [], []], 1);
  const { pull, released } = holdPulls(runtime);

  const first = await pull();
  const scope = first.run(1);
  for (const id of ['a.js', 'b.js', 'c.js']) scope.registerFactory(id, () => {});
  await first.settle();

  runtime.markStale(['a.js'], 2);
  runtime.registerFactory('b.js', () => {}, 2);
  expect(released).toStrictEqual([]);
  expect(runtime.factoryPayloads.size).toBe(1);
});

test('a payload is released when markStale drops the last factory it installed', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js', 'b.js'], [[], []], 1);
  const { pull, released } = holdPulls(runtime);

  const first = await pull();
  const scope = first.run(1);
  scope.registerFactory('a.js', () => {});
  scope.registerFactory('b.js', () => {});
  await first.settle();

  runtime.markStale(['a.js'], 2);
  expect(released).toStrictEqual([]);
  // A push at an older generation keeps the factory.
  runtime.markStale(['b.js'], 1);
  expect(released).toStrictEqual([]);
  runtime.markStale(['b.js'], 2);
  expect(released).toStrictEqual([first.url]);
  expect(runtime.factoryPayloads.size).toBe(0);
});

// In Vite's module runner, a payload awaits its hoisted external imports before its prelude
// runs, so the payload that started last is not the one that runs next.
test('two overlapping payloads each keep the factories they installed', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js', 'b.js'], [[], []], 1);
  const { pull, released } = holdPulls(runtime);

  const first = await pull();
  const second = await pull();
  expect(second.url).not.toBe(first.url);
  second.run(1).registerFactory('b.js', () => {});
  first.run(1).registerFactory('a.js', () => {});
  await second.settle();
  await first.settle();

  runtime.registerFactory('b.js', () => {}, 2);
  expect(released).toStrictEqual([second.url]);
  runtime.registerFactory('a.js', () => {}, 2);
  expect(released).toStrictEqual([second.url, first.url]);
});

test('a payload that installs no factory is released when its import settles', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js'], [[]], 1);
  runtime.markStale(['a.js'], 2);
  const { pull, released } = holdPulls(runtime);

  const empty = await pull();
  empty.run(2);
  expect(released).toStrictEqual([]);
  await empty.settle();
  expect(released).toStrictEqual([empty.url]);

  // A payload rendered before the push carries an older factory, which is not installed.
  const late = await pull();
  late.run(1).registerFactory('a.js', () => {});
  expect(runtime.hasFactory('a.js')).toBe(false);
  await late.settle();
  expect(released).toStrictEqual([empty.url, late.url]);

  // An import that fails is released too.
  const failed = await pull();
  await failed.settle(new Error('network'));
  expect(released).toStrictEqual([empty.url, late.url, failed.url]);
  expect(runtime.pulledPayloads.size).toBe(0);
});

// A reload body runs no prelude. A server that did not get `n` renders a prelude with no nonce.
// The runtime cannot know what such a payload installed, so it never releases it.
test('a payload whose prelude did not name its nonce is never released', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js'], [[]], 1);
  const { pull, released } = holdPulls(runtime);

  const reloadBody = await pull();
  await reloadBody.settle();

  const noNonce = await pull();
  runtime.beginPayload(1).registerFactory('a.js', () => {});
  await noNonce.settle();
  expect(released).toStrictEqual([]);

  runtime.markStale(['a.js'], 2);
  expect(released).toStrictEqual([]);
  expect(runtime.pulledPayloads.size).toBe(0);
});

test('a payload is not released while a module it ran still runs its code', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['watcher.js', 'dep.js'], [[1], []], 1);
  const { pull, released } = holdPulls(runtime);
  const run = (id: string) => runtime.registerModule(id);

  const first = await pull();
  const scope = first.run(1);
  scope.registerFactory('watcher.js', run);
  scope.registerFactory('dep.js', run);
  await first.settle();
  runtime.initModule('dep.js');
  runtime.initModule('watcher.js');

  // As in restamp_importer_on_interop_change: the push marks watcher.js stale, but it
  // accepts dep.js, so only dep.js runs again.
  runtime.markStale(['dep.js', 'watcher.js'], 2);
  runtime.registerFactory('dep.js', run, 2);
  runtime.removeModuleCache('dep.js');
  runtime.initModule('dep.js');
  expect(runtime.isExecuted('watcher.js')).toBe(true);
  expect(released).toStrictEqual([]);

  // A later update runs watcher.js again, and only then is the first payload unused.
  runtime.markStale(['watcher.js'], 3);
  runtime.registerFactory('watcher.js', run, 3);
  runtime.removeModuleCache('watcher.js');
  expect(released).toStrictEqual([first.url]);
});

test('a payload is released when its factory is replaced after the module it ran left the cache', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js'], [[]], 1);
  const { pull, released } = holdPulls(runtime);
  const run = (id: string) => runtime.registerModule(id);

  const first = await pull();
  first.run(1).registerFactory('a.js', run);
  await first.settle();
  runtime.initModule('a.js');

  // The factory is still installed.
  runtime.removeModuleCache('a.js');
  expect(released).toStrictEqual([]);
  runtime.registerFactory('a.js', run, 2);
  expect(released).toStrictEqual([first.url]);

  // The module now runs a factory of no payload, so nothing is released again.
  runtime.initModule('a.js');
  runtime.removeModuleCache('a.js');
  expect(released).toStrictEqual([first.url]);
  expect(runtime.modulePayloads.size).toBe(0);
});

test('a throwing onPayloadReleased does not stop the payload that caused the release', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['a.js', 'b.js'], [[], []], 1);
  const { pull } = holdPulls(runtime);
  runtime.hooks.onPayloadReleased = () => {
    throw new Error('host bug');
  };
  const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const first = await pull();
    first.run(1).registerFactory('a.js', () => {});
    await first.settle();

    const second = await pull();
    // The payload's statements, in order. Replacing a.js releases the first payload.
    const evaluate = () => {
      const scope = second.run(2);
      scope.registerFactory('a.js', () => {});
      scope.registerFactory('b.js', () => {});
    };
    expect(evaluate).not.toThrow();
    expect(runtime.hasFactory('b.js')).toBe(true);
    await second.settle();
    expect(logged).toHaveBeenCalledWith(expect.objectContaining({ message: 'host bug' }));
  } finally {
    logged.mockRestore();
  }
});

test('a throwing onPayloadReleased does not replace the error of a failed import', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js'], [[]], 1);
  runtime.hooks = {
    createModuleHotContext() {},
    onModuleCacheRemoval() {},
    onPayloadReleased: () => {
      throw new Error('host bug');
    },
  };
  runtime.importPatch = async () => {
    throw new Error('network');
  };
  const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    await expect(runtime.pullPatch(new Set())).rejects.toThrow('network');
    expect(logged).toHaveBeenCalledWith(expect.objectContaining({ message: 'host bug' }));
  } finally {
    logged.mockRestore();
  }
});

// Vite's module runner makes a new runtime on a full reload, and code from before the reload can
// still pull through the old one. Both runtimes hold the same state here, so only `n` tells their
// URLs apart.
test('two runtimes in one realm never send the same nonce', async () => {
  const { runtime: older } = await createRuntime();
  const { runtime: newer } = await createRuntime();
  const urls: string[] = [];
  for (const runtime of [older, newer]) {
    registerBuildRows(runtime, ['main.js'], [[]], 1);
    runtime.registerModule('main.js');
    runtime.importPatch = async (url: string) => {
      urls.push(url);
    };
  }

  await older.pullPatch(new Set());
  await newer.pullPatch(new Set());
  // The old runtime pulls again after the new one started.
  await older.pullPatch(new Set());
  await newer.pullPatch(new Set());
  const queries = [older.encodeHave(new Set()), newer.encodeHave(new Set())];

  expect(new Set(urls).size).toBe(4);
  const nonces = [...urls.map((url) => url.split('?')[1]), ...queries].map((query) =>
    new URLSearchParams(query).get('n'),
  );
  expect(new Set(nonces).size).toBe(6);
});

test('canRun counts the update as not executed and follows static imports', async () => {
  const { runtime } = await createRuntime();
  // main -> parent -> child
  registerBuildRows(runtime, ['main.js', 'parent.js', 'child.js'], [[1], [2], []]);
  for (const id of ['main.js', 'parent.js', 'child.js']) runtime.registerModule(id);

  expect(runtime.canRun(new Set(['parent.js']))).toBe(false);
  runtime.registerFactory('parent.js', () => {});
  // `child.js` ran and is not in the update.
  expect(runtime.canRun(new Set(['parent.js']))).toBe(true);
  // In the update, `child.js` must run again and has no factory.
  expect(runtime.canRun(new Set(['parent.js', 'child.js']))).toBe(false);
});

test('ensureRunnable pulls at most twice, then asks for a reload', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'hot.js'], [[1], []], 1);
  runtime.registerModule('main.js');
  runtime.registerModule('hot.js');

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
  };
  const result = await runtime.ensureRunnable(new Set(['hot.js']));
  expect(result).toEqual({ type: 'reload', reason: expect.stringContaining('hot.js') });
  expect(urls).toHaveLength(2);
  expect(urls[0]).toMatch(/^\/__rolldown_hmr_patch\.js\?s=7&g=1&u=bAg&e=bAQ&n=\d+$/);

  // A pull that brings the factory is enough.
  urls.length = 0;
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    const payload = runtime.beginPayload(1);
    payload.registerGraph({ ids: ['hot.js'], localCount: 1, edges: [[]], nums: [1] });
    payload.registerFactory('hot.js', () => {});
  };
  expect(await runtime.ensureRunnable(new Set(['hot.js']))).toEqual({ type: 'ready' });
  expect(urls).toHaveLength(1);
  // Nothing to pull.
  expect(await runtime.ensureRunnable(new Set(['hot.js']))).toEqual({ type: 'ready' });
  expect(urls).toHaveLength(1);
});

test('a catch-up marks the missed updates and hands their changes to the walk', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js'], [[1, 2], [], []], 1);
  for (const id of ['main.js', 'a.js', 'b.js']) runtime.registerModule(id);
  runtime.beginPayload(1).registerFactory('b.js', () => {});

  runtime.importPatch = async () => {
    // The server is at gen 3. It restamped `a.js` at gen 2 and changed `b.js` at gen 3. The
    // patch carries `a.js` as of gen 3.
    const payload = runtime.beginPayload(3);
    payload.catchUp([
      { gen: 2, staleIds: ['a.js'] },
      { gen: 3, changedIds: ['b.js'], staleIds: ['b.js'] },
    ]);
    payload.registerGraph({ ids: ['a.js'], localCount: 1, edges: [[]], nums: [1] });
    payload.registerFactory('a.js', () => {});
  };
  expect(await runtime.ensureRunnable(new Set(['a.js']))).toEqual({
    type: 'caught-up',
    changedIds: ['b.js'],
  });
  expect(runtime.knownGen).toBe(3);
  // The factory of the patch is newer than its catch-up entry, so it stays.
  expect(runtime.hasFactory('a.js')).toBe(true);
  expect(runtime.hasFactory('b.js')).toBe(false);

  // A catch-up the client already applied changes nothing.
  runtime.appliedGen = 3;
  runtime.beginPayload(3).catchUp([{ gen: 3, changedIds: ['a.js'], staleIds: ['a.js'] }]);
  expect(runtime.hasFactory('a.js')).toBe(true);
});

test('a catch-up that lands before an update of its generation applies is not walked again', async () => {
  const { runtime } = await createRuntime();
  const onCaughtUp = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onCaughtUp,
  };
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js'], [[1, 2], [], []], 1);
  for (const id of ['main.js', 'a.js', 'b.js']) runtime.registerModule(id);

  // The update of the push of gen 2 is ready, but it did not apply yet.
  runtime.markStale(['a.js'], 2);
  expect(runtime.knownGen).toBe(2);
  // A lazy chunk asked for at gen 1 lands with the catch-up of gens 2 and 3.
  runtime.beginPayload(3).catchUp([
    { gen: 2, changedIds: ['a.js'], staleIds: ['a.js'] },
    { gen: 3, changedIds: ['b.js'], staleIds: ['b.js'] },
  ]);
  // The update of gen 2 applies and runs `a.js`.
  runtime.appliedGen = 2;

  runtime.notifyCaughtUp();
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
  runtime.importPatch = async () => {};
  expect(await runtime.ensureRunnable(new Set())).toEqual({
    type: 'caught-up',
    changedIds: ['b.js'],
  });

  // When the update of gen 3 also applied first, nothing is left to walk.
  runtime.beginPayload(3).catchUp([{ gen: 3, changedIds: ['b.js'], staleIds: [] }]);
  runtime.appliedGen = 3;
  runtime.notifyCaughtUp();
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
  expect(runtime.hasCaughtUpChanges()).toBe(false);
});

test('a missing factory calls the onMissingFactory hook before it throws', async () => {
  const { runtime, MissingFactoryError } = await createRuntime();
  const onMissingFactory = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onMissingFactory,
  };
  expect(() => runtime.initModule('nope.js')).toThrow(MissingFactoryError);
  expect(onMissingFactory).toHaveBeenCalledWith('nope.js');
});

test('requestLazy pulls with the target number in l and never a path', async () => {
  const { runtime } = await createRuntime();
  // `lazy.js` is only a foreign `import()` target of `main.js`, but its number is known.
  runtime.setOutputGeneration(1);
  runtime.registerGraph({
    ids: ['main.js', 'lazy.js'],
    localCount: 1,
    edges: [[]],
    dynamicEdges: { 0: [1] },
    nums: [0, 1],
    epoch: 7,
  });
  runtime.registerModule('main.js');

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime
      .beginPayload(1)
      .registerFactory('lazy.js', (id: string) =>
        runtime.registerModule(id, { exports: { value: 1 } }),
      );
  };
  expect(await runtime.requestLazy('lazy.js')).toEqual({ value: 1 });
  expect(urls).toHaveLength(1);
  expect(urls[0]).toMatch(/^\/__rolldown_hmr_patch\.js\?s=7&g=1&l=bAg&e=bAQ&n=\d+$/);
});

test('requestLazy pulls again once, then rejects without keeping the failed load', async () => {
  const { runtime, MissingFactoryError } = await createRuntime();
  const onMissingFactory = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onMissingFactory,
  };
  registerBuildRows(runtime, ['main.js', 'lazy.js'], [[], []], 1);
  runtime.registerModule('main.js');
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
  };
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow(MissingFactoryError);
  expect(urls).toHaveLength(2);
  expect(onMissingFactory).toHaveBeenCalledWith('lazy.js');

  // The next `import()` asks again.
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow(MissingFactoryError);
  expect(urls).toHaveLength(4);
});

test('loadDynamic pulls a target the client never received, with the target as the root', async () => {
  const { runtime, MissingFactoryError } = await createRuntime();
  const onMissingFactory = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onMissingFactory,
  };
  // `route.js` is only a foreign `import()` target of `main.js`, but its number is known.
  runtime.setOutputGeneration(1);
  runtime.registerGraph({
    ids: ['main.js', 'route.js'],
    localCount: 1,
    edges: [[]],
    dynamicEdges: { 0: [1] },
    nums: [0, 1],
    epoch: 7,
  });
  runtime.registerModule('main.js');

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    const payload = runtime.beginPayload(1);
    payload.registerGraph({ ids: ['route.js'], localCount: 1, edges: [[]], nums: [1] });
    payload.registerFactory('route.js', (id: string) =>
      runtime.registerModule(id, { exports: { value: 1 } }),
    );
  };
  expect(await runtime.loadDynamic('route.js')).toEqual({ value: 1 });
  expect(urls).toHaveLength(1);
  expect(urls[0]).toMatch(/^\/__rolldown_hmr_patch\.js\?s=7&g=1&u=bAg&e=bAQ&n=\d+$/);
  // It ran, so a later `import()` needs no pull.
  expect(await runtime.loadDynamic('route.js')).toEqual({ value: 1 });
  expect(urls).toHaveLength(1);

  // A pull that does not bring the target is tried once more, then the client reloads.
  urls.length = 0;
  runtime.importPatch = async (url: string) => {
    urls.push(url);
  };
  await expect(runtime.loadDynamic('gone.js')).rejects.toThrow(MissingFactoryError);
  expect(urls).toHaveLength(2);
  expect(onMissingFactory).toHaveBeenCalledWith('gone.js');
});

test('a reload answer calls the onReloadNeeded hook once and stops all requests', async () => {
  const { runtime } = await createRuntime();
  const onReloadNeeded = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onReloadNeeded,
  };
  registerBuildRows(runtime, ['main.js', 'hot.js'], [[1], []], 1);
  runtime.registerModule('main.js');
  runtime.registerModule('hot.js');

  const urls: string[] = [];
  // What the body of a reload answer runs.
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.reloadNeeded('the epoch does not match');
  };
  expect(await runtime.ensureRunnable(new Set(['hot.js']))).toEqual({
    type: 'reload',
    reason: 'the epoch does not match',
  });
  expect(urls).toHaveLength(1);

  // Later requests are not sent, and the `import()` calls reject.
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow('the epoch does not match');
  await expect(runtime.loadDynamic('route.js')).rejects.toThrow('the epoch does not match');
  expect(urls).toHaveLength(1);
  runtime.reloadNeeded('another reason');
  expect(onReloadNeeded.mock.calls).toEqual([['the epoch does not match']]);
});

test('a failed pull of loadDynamic rejects without a reload', async () => {
  const { runtime } = await createRuntime();
  const onMissingFactory = vi.fn();
  const onReloadNeeded = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onMissingFactory,
    onReloadNeeded,
  };
  runtime.importPatch = async () => {
    throw new Error('500');
  };
  await expect(runtime.loadDynamic('route.js')).rejects.toThrow('500');
  expect(onMissingFactory).not.toHaveBeenCalled();
  expect(onReloadNeeded).not.toHaveBeenCalled();
});

test('every set of a dense or sparse client uses the shorter form', async () => {
  const { runtime } = await createRuntime();
  const ids = Array.from({ length: 3000 }, (_, i) => `m${i}.js`);
  registerBuildRows(
    runtime,
    ids,
    ids.map(() => []),
    1,
  );
  // Dense: every module from 0 to 1499 ran. A gap list needs a byte per member, a bitset a
  // byte per 8 numbers.
  for (let i = 0; i < 1500; i++) runtime.registerModule(ids[i]);
  // Sparse: a few high numbers. A gap list is a few bytes, a bitset about 375.
  for (const i of [2990, 2995, 2999]) runtime.registerFactory(ids[i], () => {});
  const query = new URLSearchParams(runtime.encodeHave(new Set(['m2000.js'])));
  for (const [key, form, nums] of [
    ['u', 'd', [2000]],
    ['e', 'b', Array.from({ length: 1500 }, (_, i) => i)],
    ['f', 'd', [2990, 2995, 2999]],
  ] as const) {
    expect(query.get(key)![0], key).toBe(form);
    expect(decodeNumSet(query.get(key)!), key).toEqual(nums);
  }
});

test('a long query goes in a POST body first, and the request carries the token', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'hot.js', 'lazy.js'], [[1], [], []], 1);
  runtime.registerModule('main.js');
  runtime.registerModule('hot.js');

  const posts: { url: string; init: RequestInit }[] = [];
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    posts.push({ url, init });
    return new Response(`token-${posts.length}`, { status: 200 });
  });
  vi.stubGlobal('fetch', fetch);
  try {
    const urls: string[] = [];
    runtime.importPatch = async (url: string) => {
      urls.push(url);
      const payload = runtime.beginPayload(1);
      payload.registerGraph({ ids: ['hot.js'], localCount: 1, edges: [[]], nums: [1] });
      payload.registerFactory('hot.js', () => {});
    };

    // A short query needs no POST.
    expect(await runtime.ensureRunnable(new Set(['hot.js']))).toEqual({ type: 'ready' });
    expect(fetch).not.toHaveBeenCalled();
    expect(urls[0]).toMatch(/^\/__rolldown_hmr_patch\.js\?s=7&g=1&u=bAg&e=bAQ&n=\d+$/);

    runtime.maxQueryLength = 10;
    runtime.factories.clear();
    expect(await runtime.ensureRunnable(new Set(['hot.js']))).toEqual({ type: 'ready' });
    expect(posts).toHaveLength(1);
    expect(posts[0].url).toBe('/__rolldown_hmr_have');
    expect(posts[0].init.method).toBe('POST');
    expect(posts[0].init.headers).toEqual({ 'content-type': 'application/x-rolldown-hmr-have' });
    const body = new URLSearchParams(String(posts[0].init.body));
    expect(body.get('u')).toBe('bAg');
    expect(body.get('e')).toBe('bAQ');
    // The token URL keeps the nonce of the query it stands for.
    expect(urls[1]).toBe(`/__rolldown_hmr_patch.js?t=token-1&n=${body.get('n')}`);

    // A server with another base overrides the endpoint.
    runtime.haveUrl = () => '/base/__rolldown_hmr_have';
    expect(await runtime.requestQuery(new Set())).toMatch(/^t=token-2&n=\d+$/);
    expect(posts[1].url).toBe('/base/__rolldown_hmr_have');

    // A client with no URL limit never posts.
    runtime.maxQueryLength = Infinity;
    expect(await runtime.requestQuery(new Set(['hot.js']))).toMatch(/^s=7&g=1&u=bAg/);
    expect(posts).toHaveLength(2);
  } finally {
    vi.unstubAllGlobals();
  }
});

test('a token URL keeps its nonce while other requests start during the POST', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js'], [[]], 1);
  runtime.registerModule('main.js');
  runtime.maxQueryLength = 0;
  let answer!: (response: Response) => void;
  let body = '';
  vi.stubGlobal(
    'fetch',
    vi.fn((_url: string, init: RequestInit) => {
      body = String(init.body);
      return new Promise<Response>((resolve) => (answer = resolve));
    }),
  );
  try {
    const pending = runtime.requestQuery(new Set());
    await vi.waitFor(() => expect(body).not.toBe(''));
    const nonce = new URLSearchParams(body).get('n');
    runtime.encodeHave(new Set());
    answer(new Response('abc', { status: 200 }));
    expect(await pending).toBe(`t=abc&n=${nonce}`);
  } finally {
    vi.unstubAllGlobals();
  }
});

test('a client that does not know its generation leaves out g in the POST body too', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js'], [[]], 1);
  runtime.registerModule('main.js');
  runtime.knownGen = -1;
  runtime.maxQueryLength = 0;
  let body = '';
  vi.stubGlobal(
    'fetch',
    vi.fn(async (_url: string, init: RequestInit) => {
      body = String(init.body);
      return new Response('abc', { status: 200 });
    }),
  );
  try {
    expect(await runtime.requestQuery(new Set())).toMatch(/^t=abc&n=\d+$/);
    // The dev engine fills in `g` after the dev server resolved the token to this body.
    expect(body).toMatch(/^s=7&e=bAQ&n=\d+$/);
  } finally {
    vi.unstubAllGlobals();
  }
});

test('requestLazy posts a long query, with its lazy root, and pulls with the token', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'lazy.js'], [[], []], 1);
  runtime.registerModule('main.js');
  runtime.maxQueryLength = 0;
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => new Response('abc'));
  vi.stubGlobal('fetch', fetch);
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.reloadNeeded('stop');
  };
  try {
    await expect(runtime.requestLazy('lazy.js')).rejects.toThrow('stop');
    expect(new URLSearchParams(fetch.mock.calls[0][1].body as string).get('l')).toBe('bAg');
    expect(urls).toHaveLength(1);
    expect(urls[0]).toMatch(/^\/__rolldown_hmr_patch\.js\?t=abc&n=\d+$/);
  } finally {
    vi.unstubAllGlobals();
  }
});

test('a failed POST rejects the request like a failed GET and keeps the dropped deps', async () => {
  const runtime = await createRuntimeWithDroppedDep();
  runtime.maxQueryLength = 0;
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response('too large', { status: 413 })),
  );
  const importPatch = vi.fn();
  runtime.importPatch = importPatch;
  try {
    await expect(runtime.loadDynamic('route.js')).rejects.toThrow('status 413');
    expect(importPatch).not.toHaveBeenCalled();
    expect([...runtime.droppedDeps]).toEqual(['b.js']);
  } finally {
    vi.unstubAllGlobals();
  }
});

test('a push that skips a generation keeps knownGen, and the next pull asks for the catch-up', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js'], [[1, 2], [], []], 1);
  for (const id of ['main.js', 'a.js', 'b.js']) runtime.registerModule(id);
  runtime.beginPayload(1).registerFactory('b.js', () => {});

  // The next generation raises knownGen.
  runtime.markStale([], 2);
  expect(runtime.knownGen).toBe(2);
  // The push of gen 3 never came. Gen 4 does not raise knownGen.
  runtime.markStale(['b.js'], 4);
  expect(runtime.knownGen).toBe(2);
  expect(runtime.pushedGen).toBe(4);

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.beginPayload(4).catchUp([
      { gen: 3, changedIds: ['a.js'], staleIds: ['a.js'] },
      { gen: 4, changedIds: ['b.js'], staleIds: ['b.js'] },
    ]);
  };
  // Nothing of the update is missing, but the client still asks for the missed update.
  expect(await runtime.ensureRunnable(new Set())).toEqual({
    type: 'caught-up',
    changedIds: ['a.js', 'b.js'],
  });
  expect(urls).toHaveLength(1);
  expect(new URLSearchParams(urls[0].split('?')[1]).get('g')).toBe('2');
  expect(runtime.knownGen).toBe(4);
  expect(await runtime.ensureRunnable(new Set())).toEqual({ type: 'ready' });
  expect(urls).toHaveLength(1);

  // A server that never brings the catch-up gets a reload after two requests.
  runtime.markStale([], 6);
  runtime.importPatch = async (url: string) => {
    urls.push(url);
  };
  expect(await runtime.ensureRunnable(new Set())).toEqual({
    type: 'reload',
    reason: 'no catch-up for generation 6 after 2 requests',
  });
  expect(urls).toHaveLength(3);
});

test('a client that ran nothing yet takes no catch-up from a push', async () => {
  const { runtime } = await createRuntime();
  // A module runner before it fetched its entry.
  runtime.knownGen = -1;
  runtime.markStale(['a.js'], 3);
  expect(runtime.knownGen).toBe(-1);
  const importPatch = vi.fn();
  runtime.importPatch = importPatch;
  expect(await runtime.ensureRunnable(new Set())).toEqual({ type: 'ready' });
  expect(importPatch).not.toHaveBeenCalled();

  // The entry is from an output at gen 1, so the update of gen 3 is missed.
  registerBuildRows(runtime, ['main.js', 'a.js'], [[1], []], 1);
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  expect(runtime.knownGen).toBe(1);
  expect(runtime.missedUpdate()).toBe(true);
});

test('a push that comes before the output ran counts as missed', async () => {
  const { runtime } = await createRuntime();
  // The HTML said gen 3, and the push of gen 4 comes while the entry chunk still loads.
  runtime.setOutputGeneration(3);
  runtime.markStale(['a.js'], 4);
  expect(runtime.knownGen).toBe(3);
  expect(runtime.missedUpdate()).toBe(false);

  // The entry of gen 3 runs the old `a.js`.
  registerBuildRows(runtime, ['main.js', 'a.js'], [[1], []], 3);
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  expect(runtime.missedUpdate()).toBe(true);

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.beginPayload(4).catchUp([{ gen: 4, changedIds: ['a.js'], staleIds: ['a.js'] }]);
  };
  expect(await runtime.ensureRunnable(new Set())).toEqual({
    type: 'caught-up',
    changedIds: ['a.js'],
  });
  expect(new URLSearchParams(urls[0].split('?')[1]).get('g')).toBe('3');
  expect(runtime.knownGen).toBe(4);
});

test('a client that does not know its generation leaves out g and learns it from the answer', async () => {
  const { runtime } = await createRuntime();
  runtime.knownGen = -1;
  runtime.registerGraph({
    ids: ['main.js', 'a.js'],
    localCount: 2,
    edges: [[1], []],
    nums: [0, 1],
    epoch: 7,
  });
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  expect(runtime.encodeHave(new Set())).toMatch(/^s=7&e=bAw&n=\d+$/);

  // The server filled in gen 6 and found the client up to date. A payload with no module is only
  // its prelude, and the prelude tells the gen.
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.beginPayload(6);
  };
  runtime.markStale(['a.js'], 6);
  expect(runtime.knownGen).toBe(-1);
  expect(await runtime.ensureRunnable(new Set())).toEqual({ type: 'ready' });
  expect(urls).toHaveLength(1);
  expect(new URLSearchParams(urls[0].split('?')[1]).has('g')).toBe(false);
  expect(runtime.knownGen).toBe(6);
  // An older payload that lands later does not lower it.
  runtime.beginPayload(5);
  expect(runtime.knownGen).toBe(6);
});

test('f lists only the factories of modules that did not run or are in the update', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js', 'c.js'], [[1, 2], [], [], []]);
  for (const id of ['main.js', 'a.js', 'b.js']) runtime.registerModule(id);
  for (const id of ['a.js', 'b.js', 'c.js']) runtime.registerFactory(id, () => {});

  // `b.js` ran and is not in the update, so its factory is left out.
  const query = new URLSearchParams(runtime.encodeHave(new Set(['a.js'])));
  // {1, 3}: `a.js` and `c.js`
  expect(query.get('f')).toBe('bCg');

  // After a module leaves the module cache, its factory is listed again.
  runtime.removeModuleCache('b.js');
  expect(new URLSearchParams(runtime.encodeHave(new Set())).get('f')).toBe('bDA');
  // After it runs, it is not.
  runtime.registerModule('b.js');
  expect(new URLSearchParams(runtime.encodeHave(new Set())).get('f')).toBe('bCA');
});

test('a dropped factory of a module that did not run is pulled again', async () => {
  const { runtime } = await createRuntime();
  // `a.js` ran and requires `b.js` inside a function, so `b.js` did not run.
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js', 'c.js'], [[1, 3], [2], [], []], 1);
  for (const id of ['main.js', 'a.js', 'c.js']) runtime.registerModule(id);
  const boot = runtime.beginPayload(1);
  boot.registerFactory('b.js', () => {});
  // `c.js` is not stale-dropped: it ran.
  boot.registerFactory('c.js', () => {});

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    const payload = runtime.beginPayload(2);
    payload.registerGraph({ ids: ['b.js'], localCount: 1, edges: [[]], nums: [2] });
    payload.registerFactory('b.js', () => {});
  };
  runtime.markStale(['b.js', 'c.js'], 2);
  expect([...runtime.droppedDeps]).toEqual(['b.js']);

  // No update pulled it, so it is pulled in the background, as a root of `u`.
  await runtime.refetchDropped();
  expect(urls).toHaveLength(1);
  // spellchecker:ignore-next-line
  expect(new URLSearchParams(urls[0].split('?')[1]).get('u')).toBe('bBA');
  expect(runtime.hasFactory('b.js')).toBe(true);
  expect(runtime.droppedDeps.size).toBe(0);
  // Nothing left to pull.
  await runtime.refetchDropped();
  expect(urls).toHaveLength(1);

  // An update that pulls carries it, so no second request is needed.
  runtime.markStale(['b.js'], 3);
  runtime.markStale(['a.js'], 4);
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    const payload = runtime.beginPayload(4);
    payload.registerFactory('a.js', () => {});
    payload.registerFactory('b.js', () => {});
  };
  expect(await runtime.ensureRunnable(new Set(['a.js']))).toEqual({ type: 'ready' });
  expect(urls).toHaveLength(2);
  // {1, 2}: `a.js` and `b.js`
  expect(new URLSearchParams(urls[1].split('?')[1]).get('u')).toBe('bBg');
  await runtime.refetchDropped();
  expect(urls).toHaveLength(2);
});

test('a dropped factory that a module which ran reaches through a factory that did not run is pulled again', async () => {
  const { runtime } = await createRuntime();
  // `a.js` ran and requires `b.js` inside a function. The factory of `b.js` runs `c.js`.
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js', 'c.js'], [[1], [2], [3], []], 1);
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  const boot = runtime.beginPayload(1);
  boot.registerFactory('b.js', () => {});
  boot.registerFactory('c.js', () => {});

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    runtime.beginPayload(2).registerFactory('c.js', () => {});
  };
  runtime.markStale(['c.js'], 2);
  expect([...runtime.droppedDeps]).toEqual(['c.js']);

  await runtime.refetchDropped();
  expect(urls).toHaveLength(1);
  expect(decodeNumSet(new URLSearchParams(urls[0].split('?')[1]).get('u')!)).toEqual([3]);
  expect(runtime.hasFactory('c.js')).toBe(true);
  expect(runtime.droppedDeps.size).toBe(0);
});

test('a module that did not run and holds no factory ends the path to a dropped factory', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js', 'c.js'], [[1], [2], [3], []], 1);
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  // `b.js` can run only after a pull brings its factory. That pull leaves after the drop, so it
  // carries `c.js` too.
  runtime.beginPayload(1).registerFactory('c.js', () => {});

  runtime.markStale(['c.js'], 2);
  expect(runtime.droppedDeps.size).toBe(0);
});

test('a dep dropped while the pull of its importer is on the way is pulled again', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'a.js', 'b.js', 'c.js'], [[1], [2], [3], []], 1);
  for (const id of ['main.js', 'a.js']) runtime.registerModule(id);
  const boot = runtime.beginPayload(1);
  boot.registerFactory('b.js', () => {});
  boot.registerFactory('c.js', () => {});

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    if (urls.length === 1) {
      // The pull for `b.js` left while the client held `c.js`, so its payload has no `c.js`. A
      // push drops `c.js` while the payload is on the way, and `b.js` has no factory then.
      runtime.markStale(['c.js'], 3);
      expect(runtime.droppedDeps.size).toBe(0);
      runtime.beginPayload(2).registerFactory('b.js', () => {});
    } else {
      runtime.beginPayload(3).registerFactory('c.js', () => {});
    }
  };
  runtime.markStale(['b.js'], 2);
  expect([...runtime.droppedDeps]).toEqual(['b.js']);

  await runtime.refetchDropped();
  expect(urls).toHaveLength(2);
  expect(decodeNumSet(new URLSearchParams(urls[1].split('?')[1]).get('u')!)).toEqual([3]);
  expect(runtime.hasFactory('c.js')).toBe(true);
  expect(runtime.droppedDeps.size).toBe(0);
});

/** `main.js` ran and requires `b.js` inside a function, and a push at gen 2 dropped `b.js`. */
async function createRuntimeWithDroppedDep() {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'b.js'], [[1], []], 1);
  runtime.registerModule('main.js');
  runtime.beginPayload(1).registerFactory('b.js', () => {});
  runtime.markStale(['b.js'], 2);
  expect([...runtime.droppedDeps]).toEqual(['b.js']);
  return runtime;
}

test('a pull that fails or brings no factory puts the dropped deps back', async () => {
  const runtime = await createRuntimeWithDroppedDep();

  runtime.importPatch = async () => {
    throw new Error('500');
  };
  await expect(runtime.pullPatch(new Set())).rejects.toThrow('500');
  expect([...runtime.droppedDeps]).toEqual(['b.js']);
  // A failed refetch is ignored, and the dep stays for the next pull.
  await runtime.refetchDropped();
  expect([...runtime.droppedDeps]).toEqual(['b.js']);

  // A reload answer brings no factory either.
  runtime.importPatch = async () => {
    runtime.reloadNeeded('the epoch does not match');
  };
  expect(await runtime.pullPatch(new Set())).toBe(1);
  expect([...runtime.droppedDeps]).toEqual(['b.js']);
});

test('a refetch runs again when a newer push dropped the dep while its payload was on the way', async () => {
  const runtime = await createRuntimeWithDroppedDep();

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    if (urls.length === 1) {
      // The push of gen 3 lands while the payload of gen 2 is on the way.
      runtime.markStale(['b.js'], 3);
      runtime.beginPayload(2).registerFactory('b.js', () => {});
    } else {
      runtime.beginPayload(3).registerFactory('b.js', () => {});
    }
  };
  await runtime.refetchDropped();
  expect(urls).toHaveLength(2);
  expect(runtime.hasFactory('b.js')).toBe(true);
  expect(runtime.droppedDeps.size).toBe(0);
});

test('a refetch whose payload is not newer does not run again', async () => {
  const runtime = await createRuntimeWithDroppedDep();
  runtime.beginPayload(2);

  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    // The server is still at gen 2, and the payload lacks `b.js`.
    runtime.beginPayload(2);
  };
  await runtime.refetchDropped();
  expect(urls).toHaveLength(1);
  expect([...runtime.droppedDeps]).toEqual(['b.js']);
});

/**
 * A client at gen 1 that ran `main.js`, holds the factory of `lazy.js`, and then missed the
 * update of gen 2: the push of gen 3 skips it.
 */
async function createRuntimeThatMissedAnUpdate() {
  const { runtime } = await createRuntime();
  const onCaughtUp = vi.fn();
  runtime.hooks = {
    createModuleHotContext: () => ({}),
    onModuleCacheRemoval: () => {},
    onCaughtUp,
  };
  registerBuildRows(runtime, ['main.js', 'lazy.js'], [[], []], 1);
  runtime.registerModule('main.js');
  runtime
    .beginPayload(1)
    .registerFactory('lazy.js', (id: string) =>
      runtime.registerModule(id, { exports: { value: 'old' } }),
    );
  runtime.markStale([], 3);
  expect(runtime.missedUpdate()).toBe(true);
  /** The catch-up: gen 2 changed `main.js` and `lazy.js`. */
  const catchUp = () => {
    const payload = runtime.beginPayload(3);
    payload.catchUp([
      { gen: 2, changedIds: ['main.js', 'lazy.js'], staleIds: ['main.js', 'lazy.js'] },
    ]);
    payload.registerFactory('lazy.js', (id: string) =>
      runtime.registerModule(id, { exports: { value: 'new' } }),
    );
  };
  return { runtime, onCaughtUp, catchUp };
}

test('requestLazy gets the catch-up before it runs a held factory', async () => {
  const { runtime, onCaughtUp, catchUp } = await createRuntimeThatMissedAnUpdate();
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    catchUp();
  };
  expect(await runtime.requestLazy('lazy.js')).toEqual({ value: 'new' });
  expect(urls).toHaveLength(1);
  expect(new URLSearchParams(urls[0].split('?')[1]).get('l')).toBe('bAg');
  expect(runtime.knownGen).toBe(3);
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
});

test('a catch-up reports no change of a module that did not run yet', async () => {
  const { runtime, onCaughtUp } = await createRuntimeThatMissedAnUpdate();
  runtime.importPatch = async () => {
    const payload = runtime.beginPayload(3);
    payload.catchUp([{ gen: 2, changedIds: ['lazy.js'], staleIds: ['lazy.js'] }]);
    payload.registerFactory('lazy.js', (id: string) =>
      runtime.registerModule(id, { exports: { value: 'new' } }),
    );
  };
  // `lazy.js` runs the code of gen 3, so walking from it would run it a second time.
  expect(await runtime.loadDynamic('lazy.js')).toEqual({ value: 'new' });
  expect(onCaughtUp).not.toHaveBeenCalled();
  expect(runtime.hasCaughtUpChanges()).toBe(false);
});

test('loadDynamic gets the catch-up before it runs a held factory', async () => {
  const { runtime, onCaughtUp, catchUp } = await createRuntimeThatMissedAnUpdate();
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    catchUp();
  };
  expect(await runtime.loadDynamic('lazy.js')).toEqual({ value: 'new' });
  expect(urls).toHaveLength(1);
  expect(new URLSearchParams(urls[0].split('?')[1]).get('g')).toBe('1');
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
});

test('requestLazy reports a catch-up when the module it loaded throws', async () => {
  const { runtime, onCaughtUp, catchUp } = await createRuntimeThatMissedAnUpdate();
  runtime.importPatch = async () => {
    catchUp();
    runtime.beginPayload(3).registerFactory('lazy.js', (id: string) => {
      runtime.registerModule(id, { exports: {} });
      throw new Error('boom');
    });
  };
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow('boom');
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
});

test('requestLazy reports a catch-up when the pull lacks the module', async () => {
  const { runtime, onCaughtUp } = await createRuntimeThatMissedAnUpdate();
  runtime.importPatch = async () => {
    runtime
      .beginPayload(3)
      .catchUp([{ gen: 2, changedIds: ['main.js', 'lazy.js'], staleIds: ['main.js', 'lazy.js'] }]);
  };
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow('lazy.js');
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
});

test('loadDynamic reports a catch-up when the pull lacks the module', async () => {
  const { runtime, onCaughtUp, catchUp } = await createRuntimeThatMissedAnUpdate();
  runtime.importPatch = async () => catchUp();
  await expect(runtime.loadDynamic('gone.js')).rejects.toThrow('gone.js');
  expect(onCaughtUp).toHaveBeenCalledTimes(1);
});

test('requestLazy asks again after a failed load, but not after an init error', async () => {
  const { runtime } = await createRuntime();
  registerBuildRows(runtime, ['main.js', 'ok.js', 'boom.js'], [[], [], []], 1);
  runtime.registerModule('main.js');

  let loads = 0;
  runtime.importPatch = async () => {
    loads++;
    if (loads === 1) throw new Error('500');
    const payload = runtime.beginPayload(1);
    payload.registerFactory('ok.js', (id: string) =>
      runtime.registerModule(id, { exports: { value: 1 } }),
    );
    payload.registerFactory('boom.js', (id: string) => {
      runtime.registerModule(id, { exports: {} });
      throw new Error('boom');
    });
  };
  await expect(runtime.requestLazy('ok.js')).rejects.toThrow('500');
  expect(await runtime.requestLazy('ok.js')).toEqual({ value: 1 });
  expect(loads).toBe(2);

  await expect(runtime.requestLazy('boom.js')).rejects.toThrow('boom');
  await expect(runtime.requestLazy('boom.js')).rejects.toThrow('boom');
  // The factory came with the payload of `ok.js`, so `boom.js` needed no load.
  expect(loads).toBe(2);
});

test('a failed lazy pull keeps the dropped deps, and the next pull asks for them', async () => {
  const runtime = await createRuntimeWithDroppedDep();
  runtime.registerGraph({ ids: ['lazy.js'], localCount: 0, edges: [], nums: [2] });
  const urls: string[] = [];
  runtime.importPatch = async (url: string) => {
    urls.push(url);
    throw new Error('500');
  };
  await expect(runtime.requestLazy('lazy.js')).rejects.toThrow('500');
  expect([...runtime.droppedDeps]).toEqual(['b.js']);
  const query = new URLSearchParams(urls[0].split('?')[1]);
  // `b.js` is 1 and `lazy.js` is 2.
  // spellchecker:ignore-next-line
  expect([query.get('u'), query.get('l')]).toEqual(['bAg', 'bBA']);
});
