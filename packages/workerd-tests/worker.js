// The worker half of `packages/workerd-tests/suite.mjs`: runs INSIDE workerd and
// returns JSON reports the driver asserts on. The sibling specifiers below come
// from the driver's explicit Miniflare `modules` list (`@rolldown/workerd` dist).
import * as workerdApi from './workerd.browser.mjs';
import wasmModule from './rolldown-binding.wasm32-wasip1.wasm';

const { build, createInstance, minify, transform } = workerdApi;

// ---------------------------------------------------------------------------
// Error reporting helpers. Errors cannot cross the workerd/Node boundary, so
// everything the driver asserts on is flattened into plain JSON here.

function errInfo(error) {
  return {
    isError: error instanceof Error,
    message: typeof error?.message === 'string' ? error.message : String(error),
    errorCount: Array.isArray(error?.errors) ? error.errors.length : null,
    errorMessages: Array.isArray(error?.errors)
      ? error.errors.map((item) => String(item?.message ?? item))
      : null,
    hasStack: typeof error?.stack === 'string' && error.stack.length > 0,
    frameCount: Array.isArray(error?.errors)
      ? error.errors.filter((item) => typeof item?.frame === 'string' && item.frame.length > 0)
          .length
      : 0,
  };
}

/**
 * Await `work` and flatten the outcome. Resolved values are NOT carried into the
 * report -- a `RolldownOutput` would blow up the response body -- so pass
 * `describe` to record a small summary instead.
 */
async function settle(work, describe = () => true) {
  try {
    return { ok: true, value: describe(await work) };
  } catch (error) {
    return { ok: false, error: errInfo(error) };
  }
}

const isChunk = (result) => result?.output?.[0]?.type === 'chunk';

// Every instance the cases create, so the report can say whether one was left undisposed.
const created = [];

async function newInstance() {
  const instance = await createInstance(wasmModule);
  created.push(instance);
  return instance;
}

/** Run `run` on a new instance, dispose it, and report whether disposal completed. */
async function withInstance(run) {
  const instance = await newInstance();
  let report;
  try {
    report = await run(instance);
  } finally {
    await instance.dispose();
  }
  return { ...report, disposed: instance.disposed };
}

// ---------------------------------------------------------------------------
// Behaviour graph: a 26-module fan. 1 entry + 4 features * 5 leaves + 1 shared.
// Every hook is load-bearing by construction:
//   * imports use a `~` prefix that ONLY resolveId can turn into a real id,
//   * module bodies exist only in the plugin's map, so ONLY load can serve them,
//   * leaves carry a `__LEAF_FACTOR__` token that ONLY transform can replace
//     (left in place, it fails the driver's leftover-token and total checks).
const FEATURES = 4;
const LEAVES = 5;
const BASE = 7;

// workerd requires this module's ONLY export to be the default handler, so the
// expected total (390) is asserted on the driver side rather than exported here.
// Its derivation:
//   leaf(i, j) = BASE * (i + 1) + j
//   feat(i)    = sum over j in 0..4 of leaf(i, j) = 5 * BASE * (i + 1) + 10
//   total      = sum over i in 0..3 of feat(i)
//              = 5 * 7 * (1 + 2 + 3 + 4) + 4 * 10 = 350 + 40 = 390

function fanFiles() {
  const files = new Map();
  files.set('fan:shared.js', `export const BASE = ${BASE};\n`);
  for (let i = 0; i < FEATURES; i += 1) {
    const imports = [];
    const names = [];
    for (let j = 0; j < LEAVES; j += 1) {
      files.set(
        `fan:leaf-${i}-${j}.js`,
        `import { BASE } from '~shared';\nexport const v = BASE * __LEAF_FACTOR__ + ${j};\n`,
      );
      imports.push(`import { v as l${j} } from '~leaf-${i}-${j}';`);
      names.push(`l${j}`);
    }
    files.set(
      `fan:feat-${i}.js`,
      `${imports.join('\n')}\nexport const sum${i} = ${names.join(' + ')};\n`,
    );
  }
  const featureNames = Array.from({ length: FEATURES }, (_, i) => `sum${i}`);
  files.set(
    'fan:entry.js',
    [
      ...featureNames.map((name, i) => `import { ${name} } from '~feat-${i}';`),
      `export const total = ${featureNames.join(' + ')};`,
      "export const stamp = '__STAMP__';",
      'export const moduleTag = String(total) + stamp;',
    ].join('\n') + '\n',
  );
  // Two more entries over the SAME fan, for the concurrency case. Each adds an
  // offset only it supplies, so the two concurrent results are told apart by the
  // value they compute: an empty, cross-wired or silently shared result cannot
  // fake the other side's total.
  for (const [tag, offset] of [
    ['a', 1000],
    ['b', 2000],
  ]) {
    files.set(
      `fan:entry-${tag}.js`,
      [
        ...featureNames.map((name, i) => `import { ${name} } from '~feat-${i}';`),
        `export const tag = '${tag}';`,
        `export const total = ${featureNames.join(' + ')} + ${offset};`,
      ].join('\n') + '\n',
    );
  }
  // An entry whose sole import can never be resolved by any hook.
  files.set(
    'fan:bad-entry.js',
    "import { q } from './definitely-not-resolvable.js';\nexport const y = q;\n",
  );
  return files;
}

function newTrace() {
  return {
    resolved: [],
    loaded: [],
    transformed: [],
    generateBundleCalls: 0,
    bundleKeys: [],
  };
}

function fanPlugin(trace, files) {
  return {
    name: 'workerd-suite-fan',
    resolveId(source, importer) {
      if (files.has(source)) {
        trace.resolved.push(source);
        return source;
      }
      if (source.startsWith('~') && typeof importer === 'string' && importer.startsWith('fan:')) {
        const target = `fan:${source.slice(1)}.js`;
        if (files.has(target)) {
          trace.resolved.push(target);
          return target;
        }
      }
      return null;
    },
    load(id) {
      if (!files.has(id)) return null;
      trace.loaded.push(id);
      return files.get(id);
    },
    transform(code, id) {
      if (!id.startsWith('fan:')) return null;
      let next = code;
      let touched = false;
      if (next.includes('__LEAF_FACTOR__')) {
        const match = /^fan:leaf-(\d+)-\d+\.js$/.exec(id);
        if (!match) throw new Error(`__LEAF_FACTOR__ token outside a leaf module: ${id}`);
        next = next.replaceAll('__LEAF_FACTOR__', String(Number(match[1]) + 1));
        touched = true;
      }
      if (next.includes('__STAMP__')) {
        next = next.replaceAll('__STAMP__', '-transformed-by-workerd-suite');
        touched = true;
      }
      if (!touched) return null;
      trace.transformed.push(id);
      return { code: next };
    },
  };
}

/** A generateBundle hook that emits an asset derived from the real bundle. */
function emitManifestPlugin(trace) {
  return {
    name: 'workerd-suite-manifest',
    generateBundle(_options, bundle) {
      trace.generateBundleCalls += 1;
      trace.bundleKeys = Object.keys(bundle);
      this.emitFile({
        type: 'asset',
        fileName: 'suite-manifest.json',
        source: JSON.stringify({ entries: trace.bundleKeys }),
      });
    },
  };
}

// ---------------------------------------------------------------------------
// CASE 1: a real multi-module build through the high-level `build()` API.
async function caseMultiModuleBuild() {
  const trace = newTrace();
  const files = fanFiles();
  return withInstance(async (instance) => {
    const result = await build({
      instance,
      input: 'fan:entry.js',
      plugins: [fanPlugin(trace, files), emitManifestPlugin(trace)],
      output: { format: 'esm' },
    });
    return describeMultiModuleBuild(result, trace);
  });
}

function describeMultiModuleBuild(result, trace) {
  const chunks = result.output.filter((item) => item.type === 'chunk');
  const assets = result.output.filter((item) => item.type === 'asset');
  const chunk = chunks[0];
  const manifest = assets.find((asset) => asset.fileName === 'suite-manifest.json');

  return {
    chunkCount: chunks.length,
    assetCount: assets.length,
    fileName: chunk?.fileName ?? null,
    // The driver executes this code in Node and checks the computed exports.
    code: chunk?.code ?? null,
    moduleCount: chunk ? Object.keys(chunk.modules).length : 0,
    loadedCount: new Set(trace.loaded).size,
    transformedCount: new Set(trace.transformed).size,
    resolvedDistinct: new Set(trace.resolved).size,
    generateBundleCalls: trace.generateBundleCalls,
    manifestSource: manifest ? String(manifest.source) : null,
    leftoverLeafToken: chunk?.code?.includes('__LEAF_FACTOR__') ?? null,
    leftoverStampToken: chunk?.code?.includes('__STAMP__') ?? null,
  };
}

// ---------------------------------------------------------------------------
// CASE 2: the error surface of an unresolvable import.
async function caseErrorSurface() {
  const files = fanFiles();
  const instance = await newInstance();
  let caught = null;
  let reuse = null;
  try {
    try {
      await build({
        instance,
        input: 'fan:bad-entry.js',
        plugins: [fanPlugin(newTrace(), files)],
      });
    } catch (error) {
      caught = errInfo(error);
    }
    // Contract: a failed build leaves the very same instance fully usable.
    const trace = newTrace();
    const result = await build({
      instance,
      input: 'fan:entry.js',
      plugins: [fanPlugin(trace, files)],
      output: { format: 'esm' },
    });
    reuse = {
      ok: result.output[0]?.type === 'chunk',
      loadedCount: new Set(trace.loaded).size,
    };
  } finally {
    await instance.dispose();
  }
  return {
    caught,
    reuse,
    disposed: instance.disposed,
  };
}

// ---------------------------------------------------------------------------
// CASE 3: instance lifecycle contracts. A build holds its instance from the
// first hook to the end of closeBundle; dispose() is refused for that whole
// window and succeeds once the build settles.
async function caseLifecycle() {
  const files = fanFiles();
  const instanceA = await newInstance();
  const instanceB = await newInstance();
  const out = {};
  try {
    let release;
    const parked = new Promise((resolve) => {
      release = resolve;
    });
    let entered;
    const enteredHook = new Promise((resolve) => {
      entered = resolve;
    });
    let disposeInCloseBundle = null;
    const holdPlugin = { ...fanPlugin(newTrace(), files), name: 'workerd-suite-hold' };
    holdPlugin.load = async (id) => {
      if (!files.has(id)) return null;
      if (id === 'fan:shared.js') {
        entered();
        await parked;
      }
      return files.get(id);
    };
    holdPlugin.closeBundle = async () => {
      disposeInCloseBundle = await settle(instanceA.dispose());
    };
    const slow = build({ instance: instanceA, input: 'fan:entry.js', plugins: [holdPlugin] });
    slow.catch(() => {});
    await enteredHook;

    out.disposeWhileBuilding = await settle(instanceA.dispose());
    release();
    out.slowBuild = await settle(slow, isChunk);
    out.disposeInCloseBundle = disposeInCloseBundle;

    // The settled build released the slot, so a *second* instance now builds.
    out.otherInstanceAfterBuild = await settle(
      build({
        instance: instanceB,
        input: 'fan:entry.js',
        plugins: [fanPlugin(newTrace(), files)],
      }),
      isChunk,
    );
  } finally {
    out.disposeAfterBuild = await settle(instanceA.dispose());
    await instanceB.dispose();
  }
  out.memoryBytesAfterDispose = instanceA.memoryBytes;
  out.buildAfterDispose = await settle(
    build({ instance: instanceA, input: 'fan:entry.js', plugins: [fanPlugin(newTrace(), files)] }),
    isChunk,
  );
  out.instanceADisposed = instanceA.disposed;
  out.instanceBDisposed = instanceB.disposed;
  return out;
}

/**
 * Flatten one half of the concurrent pair. The driver executes `code` and checks
 * `entriesLoaded`, so a build that returns the other's output or nothing fails.
 */
function describeConcurrent(settled, trace) {
  if (settled.status !== 'fulfilled') {
    return { ok: false, error: errInfo(settled.reason) };
  }
  const chunk = settled.value.output.find((item) => item.type === 'chunk');
  return {
    ok: chunk !== undefined,
    fileName: chunk?.fileName ?? null,
    code: chunk?.code ?? null,
    loadedCount: new Set(trace.loaded).size,
    entriesLoaded: Array.from(new Set(trace.loaded.filter((id) => id.startsWith('fan:entry-')))),
  };
}

// ---------------------------------------------------------------------------
// CASE 4: concurrency and single-slot admission.
async function caseConcurrency() {
  const files = fanFiles();
  const out = {};

  // (a) Two concurrent builds on ONE shared instance must both succeed, each
  //     with ITS OWN result -- hence distinct entries with distinct totals.
  {
    const shared = await newInstance();
    const traceA = newTrace();
    const traceB = newTrace();
    try {
      const [first, second] = await Promise.allSettled([
        build({
          instance: shared,
          input: 'fan:entry-a.js',
          plugins: [fanPlugin(traceA, files)],
          output: { format: 'esm' },
        }),
        build({
          instance: shared,
          input: 'fan:entry-b.js',
          plugins: [fanPlugin(traceB, files)],
          output: { format: 'esm' },
        }),
      ]);
      out.concurrentSameInstance = {
        first: describeConcurrent(first, traceA),
        second: describeConcurrent(second, traceB),
      };
    } finally {
      await shared.dispose();
    }
  }

  // (b) A build on a SECOND instance while the first is active is refused.
  //     The first build is parked inside its own load hook so the window is
  //     deterministic rather than timing-dependent.
  {
    const instanceA = await newInstance();
    const instanceB = await newInstance();
    let release;
    const parked = new Promise((resolve) => {
      release = resolve;
    });
    let entered;
    const enteredHook = new Promise((resolve) => {
      entered = resolve;
    });
    const holdPlugin = { ...fanPlugin(newTrace(), files), name: 'workerd-suite-hold' };
    holdPlugin.load = async (id) => {
      if (!files.has(id)) return null;
      if (id === 'fan:shared.js') {
        entered();
        await parked;
      }
      return files.get(id);
    };
    try {
      const slow = build({ instance: instanceA, input: 'fan:entry.js', plugins: [holdPlugin] });
      slow.catch(() => {});
      await enteredHook;
      out.secondInstanceWhileActive = await settle(
        build({
          instance: instanceB,
          input: 'fan:entry.js',
          plugins: [fanPlugin(newTrace(), files)],
        }),
        isChunk,
      );
      release();
      out.slowBuild = await settle(slow, isChunk);

      // (c) Once the first build released the slot, instance B is admitted.
      out.secondInstanceAfterRelease = await settle(
        build({
          instance: instanceB,
          input: 'fan:entry.js',
          plugins: [fanPlugin(newTrace(), files)],
        }),
        isChunk,
      );
    } finally {
      await instanceA.dispose();
      await instanceB.dispose();
    }
  }

  return out;
}

// ---------------------------------------------------------------------------
// CASE 6: fire-and-forget `this.load()` -- the documented un-awaited pattern
// (docs/apis/plugin-api/inter-plugin-communication.md) plus the self-load shape of
// packages/rolldown/tests/fixtures/plugin/context/cycle-load-error. An awaited
// load runs alongside as the control.
async function caseFireAndForgetLoad() {
  const files = fanFiles();
  let awaitedCodeType = null;
  return withInstance(async (instance) => {
    const result = await build({
      instance,
      input: 'fan:entry.js',
      plugins: [
        {
          name: 'fire-and-forget-load',
          buildStart() {
            // Documented shape: trigger loading, deliberately no await.
            this.load({ id: 'fan:shared.js' });
          },
          async load(id) {
            // cycle-load-error shape: un-awaited self-load of the module
            // currently loading (a CYCLE_LOADING warning, never an error).
            this.load({ id });
            if (id === 'fan:entry.js') {
              const info = await this.load({ id: 'fan:leaf-0-0.js' });
              awaitedCodeType = typeof info?.code;
            }
            return null;
          },
        },
        fanPlugin(newTrace(), files),
      ],
      output: { format: 'esm' },
    });
    return {
      chunkCount: result.output.filter((item) => item.type === 'chunk').length,
      awaitedCodeType,
    };
  });
}

// CASE 7: a caller-owned instance still builds after repeated failed builds.
async function caseFailedBuildReuse() {
  const rounds = 10;
  const instance = await newInstance();
  let failures = 0;
  try {
    for (let i = 0; i < rounds; i++) {
      try {
        await build({
          instance,
          input: 'virt:main.js',
          plugins: [
            {
              name: 'failing-load',
              resolveId: (source) => (source === 'virt:main.js' ? source : null),
              load() {
                throw new Error('deliberate load failure');
              },
            },
          ],
          output: { format: 'esm' },
        });
        return { unexpectedSuccess: true };
      } catch (e) {
        if (!/deliberate load failure/.test(String(e?.message ?? e))) throw e;
        failures += 1;
      }
    }
    const recovered = await build({
      instance,
      input: 'virt:main.js',
      plugins: [
        {
          name: 'recovering-load',
          resolveId: (source) => (source === 'virt:main.js' ? source : null),
          load: () => 'export default 1;',
        },
      ],
      output: { format: 'esm' },
    });
    return {
      failures,
      recoveredChunkCount: recovered.output.filter((item) => item.type === 'chunk').length,
    };
  } finally {
    await instance.dispose();
  }
}

// ---------------------------------------------------------------------------
// CASE 5: workerd entry surface and instance handle contract.
async function caseCapabilities() {
  const instance = await newInstance();
  try {
    return {
      instanceKeys: Object.keys(instance).sort(),
      entryExports: Object.keys(workerdApi).sort(),
      watchExported: 'watch' in workerdApi,
      memoryBytes: instance.memoryBytes,
    };
  } finally {
    await instance.dispose();
  }
}

// ---------------------------------------------------------------------------
// CASE 8: single-file transform and minify, the esbuild-wasm `transform` use.
async function caseTransformMinify() {
  const instance = await newInstance();
  let report;
  try {
    const ts = await transform(
      'input.ts',
      'enum E { A = 1 }\nexport const x: number = E.A as number;\nexport function f<T>(v: T): T { return v; }\n',
      { instance },
    );
    const jsx = await transform(
      'app.tsx',
      'export const App = () => <div className="a">{1 + 1}</div>;\n',
      {
        instance,
        jsx: { runtime: 'automatic' },
      },
    );
    const lowered = await transform('lower.js', 'export const v = a?.b ?? c;\n', {
      instance,
      target: 'es2019',
    });
    const bad = await transform('bad.ts', 'let = ;\n', { instance });
    const min = await minify(
      'm.js',
      'export function add(first, second) {\n  return first + second;\n}\n',
      {
        instance,
      },
    );
    report = {
      tsCode: ts.code,
      tsErrors: ts.errors.length,
      jsxCode: jsx.code,
      loweredCode: lowered.code,
      badErrors: bad.errors.length,
      minCode: min.code,
    };
  } finally {
    await instance.dispose();
  }
  return report;
}

// ---------------------------------------------------------------------------
// CASE 9: modules fetched over the network inside hooks, as an esbuild-wasm
// Worker loads them from a CDN, KV or R2. The driver's `outboundService` serves
// https://cdn.test/ with a delay, so every `load` waits on real host I/O.
function cdnPlugin(stats) {
  return {
    name: 'cdn',
    resolveId(source, importer) {
      if (/^https?:\/\//.test(source)) return source;
      if (importer && (source.startsWith('./') || source.startsWith('../'))) {
        return new URL(source, importer).href;
      }
      return null;
    },
    async load(id) {
      if (!id.startsWith('https://')) return null;
      stats.fetches += 1;
      const response = await fetch(id);
      if (!response.ok) throw new Error(`fetch ${id}: ${response.status}`);
      const code = await response.text();
      const moduleType = id.endsWith('.ts') ? 'ts' : id.endsWith('.json') ? 'json' : 'js';
      return { code, moduleType };
    },
  };
}

async function caseCdnFetch() {
  const stats = { fetches: 0 };
  return withInstance(async (instance) => {
    const result = await build({
      instance,
      input: 'https://cdn.test/app/main.js',
      plugins: [cdnPlugin(stats)],
      output: { format: 'esm', minify: true },
    });
    const chunk = result.output.find((item) => item.type === 'chunk');
    return {
      fetches: stats.fetches,
      code: chunk.code,
      moduleCount: Object.keys(chunk.modules).length,
    };
  });
}

// ---------------------------------------------------------------------------
// CASE 10: a trap breaks only its instance. An oversized module runs a 10 MiB
// instance out of Wasm memory while another build on it waits in `load`.
async function caseTrap() {
  const files = fanFiles();
  const instance = await createInstance(wasmModule, { maximumMemoryPages: 160 });
  created.push(instance);
  let release;
  const parked = new Promise((resolve) => {
    release = resolve;
  });
  let entered;
  const enteredHook = new Promise((resolve) => {
    entered = resolve;
  });
  const holdPlugin = { ...fanPlugin(newTrace(), files), name: 'workerd-suite-hold' };
  holdPlugin.load = async (id) => {
    if (!files.has(id)) return null;
    if (id === 'fan:shared.js') {
      entered();
      await parked;
    }
    return files.get(id);
  };
  const oversized = Array.from({ length: 100_000 }, (_, i) => `export const v${i} = ${i};`);
  const out = {};
  try {
    const waiting = build({ instance, input: 'fan:entry.js', plugins: [holdPlugin] });
    waiting.catch(() => {});
    await enteredHook;
    let error;
    try {
      await build({
        instance,
        input: 'virt:big.js',
        plugins: [
          {
            name: 'oversized',
            resolveId: (id) => (id === 'virt:big.js' ? id : null),
            load: (id) => (id === 'virt:big.js' ? oversized.join('\n') : null),
          },
        ],
      });
    } catch (e) {
      error = e;
    }
    out.oversized = error ? errInfo(error) : null;
    out.causeName = error?.cause?.name ?? null;
    out.broken = instance.broken;
    out.waitingSameError = await waiting.then(
      () => false,
      (e) => e === error,
    );
    release();
    out.laterBuildSameError = await build({
      instance,
      input: 'fan:entry.js',
      plugins: [fanPlugin(newTrace(), files)],
    }).then(
      () => false,
      (e) => e === error,
    );
    await instance.dispose();
    out.disposed = instance.disposed;
    out.memoryBytesAfterDispose = instance.memoryBytes;
  } finally {
    release();
  }
  out.fresh = await withInstance(async (fresh) => ({
    built: isChunk(
      await build({
        instance: fresh,
        input: 'fan:entry.js',
        plugins: [fanPlugin(newTrace(), files)],
      }),
    ),
  }));
  return out;
}

// ---------------------------------------------------------------------------
export default {
  async fetch(request) {
    const url = new URL(request.url);
    let payload;
    try {
      if (url.pathname === '/behavior') {
        // One warm-up build first, so the cases start from a warm isolate: it
        // pays the first-touch Wasm growth.
        const files = fanFiles();
        await withInstance((instance) =>
          build({ instance, input: 'fan:entry.js', plugins: [fanPlugin(newTrace(), files)] }),
        );

        const report = { ok: true, cases: {} };
        const steps = [
          ['multiModuleBuild', caseMultiModuleBuild],
          ['errorSurface', caseErrorSurface],
          ['lifecycle', caseLifecycle],
          ['concurrency', caseConcurrency],
          ['capabilities', caseCapabilities],
          ['fireAndForgetLoad', caseFireAndForgetLoad],
          ['failedBuildReuse', caseFailedBuildReuse],
          ['transformMinify', caseTransformMinify],
          ['cdnFetch', caseCdnFetch],
          ['trap', caseTrap],
        ];
        for (const [name, fn] of steps) {
          try {
            report.cases[name] = await fn();
          } catch (e) {
            report.ok = false;
            report.cases[name] = { unexpected: errInfo(e), stack: String(e?.stack ?? e) };
          }
        }
        report.undisposed = created.filter((instance) => !instance.disposed).length;
        payload = report;
      } else {
        payload = { error: `unknown route ${url.pathname}` };
      }
    } catch (e) {
      payload = { error: String(e?.stack ?? e) };
    }
    return new Response(JSON.stringify(payload), {
      headers: { 'content-type': 'application/json' },
    });
  },
};
