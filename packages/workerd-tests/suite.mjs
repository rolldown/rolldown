// End-to-end suite for `@rolldown/workerd` inside real workerd (via
// Miniflare): multi-module build, error surface, lifecycle/admission.
//
// Runs against `packages/workerd/dist`, and first checks what the packed
// package exports.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripVTControlCharacters } from 'node:util';

import { Miniflare } from 'miniflare';

import { findBareRuntimeImports } from '../../scripts/wasi/bare-runtime-imports.mjs';

const repoRoot = fileURLToPath(new URL('../../', import.meta.url));

const args = new Map(
  process.argv
    .slice(2)
    .map((arg) => arg.split('=', 2))
    .filter((entry) => entry.length === 2),
);

const distDir = path.resolve(repoRoot, args.get('--dist') ?? 'packages/workerd/dist');

// ---------------------------------------------------------------------------
// Artifact preflight: a missing artifact is a hard failure naming the command
// that builds it, never a silent skip.
const workerdEntry = path.join(distDir, 'workerd.browser.mjs');
const wasmBinary = path.join(distDir, 'rolldown-binding.wasm32-wasip1.wasm');
const workerSource = path.join(repoRoot, 'packages/workerd-tests/worker.js');
const moduleScopeWorkerSource = path.join(
  repoRoot,
  'packages/workerd-tests/module-scope-worker.js',
);

for (const [label, file] of [
  ['@rolldown/workerd entry', workerdEntry],
  ['single-thread WASI binary', wasmBinary],
  ['workerd suite worker', workerSource],
  ['workerd module-scope worker', moduleScopeWorkerSource],
]) {
  if (!existsSync(file)) {
    throw new Error(
      `Missing ${label}: ${path.relative(repoRoot, file)}\n` +
        'Build it first with `just build-workerd` (or, on the WASI lane, ' +
        '`just build-rolldown-wasi-single` followed by ' +
        "`vp run --filter '@rolldown/workerd' build-node`).",
    );
  }
}

const workerSourceText = await readFile(workerSource, 'utf8');

// The bundle must carry its own emnapi, wasm runtime and Buffer, and register
// both CurrentThread hosts. Property names survive bundling; local names may not.
const workerdEntryText = await readFile(workerdEntry, 'utf8');
assert.deepEqual(findBareRuntimeImports(workerdEntryText, 'module'), []);
assert.doesNotMatch(workerdEntryText, /from\s+['"]node:/);
for (const exportName of [
  'getCurrentThreadTaskHostContractVersion',
  'isCurrentThreadHostRegistrationActive',
  'reserveCurrentThreadHostRegistration',
  'registerCurrentThreadTaskHost',
  'unregisterCurrentThreadTaskHost',
  'registerTimerHost',
  'unregisterTimerHost',
]) {
  assert.match(
    workerdEntryText,
    new RegExp('([\'"`])' + exportName + '\\1|\\.' + exportName + '\\b'),
  );
}
assert.match(
  workerdEntryText,
  /The managed workerd binding does not support CurrentThread task hosting/,
);
assert.match(
  workerdEntryText,
  /The managed workerd binding does not support exact timer-host disposal/,
);
assert.match(workerdEntryText, /CurrentThread task-host contract version/);
assert.match(workerdEntryText, /CURRENT_THREAD_TASK_HOST_CONTRACT_VERSION\w* = 4\b/);
assert.match(workerdEntryText, /Cannot dispose this workerd Rolldown instance with/);
assert.doesNotMatch(
  workerdEntryText,
  /driveCurrentThreadRuntimeTasks|cancelCurrentThreadRuntimeTaskDispatch|dispatchHigh|dispatchLow/,
);

// Cloudflare's bundlers load the package through the `workerd` export
// condition. Resolve it from the packed tarball; realpathSync throws if a file
// was not packed.
const packageDir = path.dirname(distDir);
const packRoot = mkdtempSync(path.join(tmpdir(), 'rolldown-workerd-pack-'));
try {
  const [{ filename }] = JSON.parse(
    execFileSync('npm', ['pack', '--json', '--pack-destination', packRoot], {
      cwd: packageDir,
      encoding: 'utf8',
    }),
  );
  const installed = path.join(packRoot, 'node_modules/@rolldown/workerd');
  mkdirSync(installed, { recursive: true });
  execFileSync('tar', [
    '-xzf',
    path.join(packRoot, filename),
    '-C',
    installed,
    '--strip-components=1',
  ]);
  for (const [specifier, file] of [
    ['@rolldown/workerd', 'dist/workerd.browser.mjs'],
    ['@rolldown/workerd/wasm', 'dist/rolldown-binding.wasm32-wasip1.wasm'],
  ]) {
    const url = execFileSync(
      process.execPath,
      [
        '--conditions=workerd',
        '--input-type=module',
        '-e',
        `console.log(import.meta.resolve(${JSON.stringify(specifier)}))`,
      ],
      { cwd: packRoot, encoding: 'utf8' },
    ).trim();
    assert.equal(fileURLToPath(url), realpathSync(path.join(installed, file)), specifier);
  }
} finally {
  rmSync(packRoot, { recursive: true, force: true });
}

// A fake CDN for case 9: ES modules (JS, TS, JSON) that import each other by
// relative and absolute URL. Each response waits a little, so the worker's
// `load` hooks overlap only if the build really issues them concurrently.
const cdnFiles = {
  'https://cdn.test/app/main.js':
    "import { sum } from './lib/math.ts';\nimport data from './data.json';\nimport { label } from 'https://cdn.test/pkg/label@1/index.js';\nexport const answer = sum(data.values);\nexport const text = label(answer);\n",
  'https://cdn.test/app/lib/math.ts':
    "import { add } from '../../pkg/add@2/index.js';\nexport function sum(values: number[]): number { return values.reduce((total: number, value: number) => add(total, value), 0); }\n",
  'https://cdn.test/app/data.json': '{ "values": [4, 8, 15, 16, 23, 4] }',
  'https://cdn.test/pkg/add@2/index.js': 'export const add = (a, b) => a + b;\n',
  'https://cdn.test/pkg/label@1/index.js':
    "import { add } from '../add@2/index.js';\nexport const label = (n) => `answer=${add(n, 0)}`;\n",
};
const cdnStats = { requests: 0, inFlight: 0, maxInFlight: 0 };
async function cdnOutbound(request) {
  const url = new URL(request.url).href;
  cdnStats.requests += 1;
  cdnStats.inFlight += 1;
  cdnStats.maxInFlight = Math.max(cdnStats.maxInFlight, cdnStats.inFlight);
  await new Promise((resolve) => setTimeout(resolve, 20));
  cdnStats.inFlight -= 1;
  const body = cdnFiles[url];
  return body === undefined ? new Response('not found', { status: 404 }) : new Response(body);
}

/**
 * Start a FRESH workerd isolate running `source`. Module names are paths
 * relative to `modulesRoot`, so the worker's sibling specifiers resolve to the
 * real dist artifacts; `contents` lets the worker source live outside `dist/`.
 */
function startWorker(source) {
  return new Miniflare({
    outboundService: cdnOutbound,
    compatibilityDate: '2026-06-01',
    modulesRoot: distDir,
    modules: [
      {
        type: 'ESModule',
        path: path.join(distDir, '__rolldown-workerd-suite.js'),
        contents: source,
      },
      { type: 'ESModule', path: workerdEntry },
      { type: 'CompiledWasm', path: wasmBinary },
    ],
  });
}

async function responseText(response) {
  const body = await response.text();
  assert.equal(response.status, 200, `worker returned ${response.status}: ${body.slice(0, 2000)}`);
  return body;
}

/** Run one request against a fresh isolate of the suite worker. */
async function dispatch(route) {
  const miniflare = startWorker(workerSourceText);
  try {
    return JSON.parse(
      await responseText(await miniflare.dispatchFetch(`http://localhost${route}`)),
    );
  } finally {
    await miniflare.dispose();
  }
}

const started = Date.now();
const elapsed = () => `${((Date.now() - started) / 1000).toFixed(1)}s`;

console.log(`workerd suite: dist=${path.relative(repoRoot, distDir)}`);

const behavior = await dispatch('/behavior');
if (behavior.error) throw new Error(`worker failed before reporting: ${behavior.error}`);
assert.equal(behavior.ok, true, `a case threw unexpectedly: ${JSON.stringify(behavior, null, 2)}`);

const {
  multiModuleBuild,
  errorSurface,
  lifecycle,
  concurrency,
  capabilities,
  fireAndForgetLoad,
  failedBuildReuse,
  transformMinify,
  cdnFetch,
  trap,
} = behavior.cases;

// --- CASE 1: multi-module build through the high-level API -----------------
assert.equal(multiModuleBuild.chunkCount, 1, 'expected exactly one chunk');
assert.equal(multiModuleBuild.loadedCount, 26, 'load() must have served all 26 fan modules');
assert.equal(
  multiModuleBuild.transformedCount,
  21,
  'transform() must have rewritten 20 leaves + the entry',
);
assert.ok(
  multiModuleBuild.resolvedDistinct >= 26,
  `resolveId() must have resolved every module, saw ${multiModuleBuild.resolvedDistinct}`,
);
assert.ok(
  multiModuleBuild.moduleCount >= 20,
  `chunk must retain a 20+ module graph, saw ${multiModuleBuild.moduleCount}`,
);
assert.equal(multiModuleBuild.leftoverLeafToken, false, 'a __LEAF_FACTOR__ token survived');
assert.equal(multiModuleBuild.leftoverStampToken, false, 'a __STAMP__ token survived');
assert.equal(multiModuleBuild.generateBundleCalls, 1, 'generateBundle must run exactly once');
assert.equal(multiModuleBuild.assetCount, 1, 'generateBundle emitFile must add one asset');
assert.deepEqual(
  JSON.parse(multiModuleBuild.manifestSource),
  { entries: [multiModuleBuild.fileName] },
  'the emitted manifest must describe the real bundle',
);
assert.equal(multiModuleBuild.disposed, true, 'the instance must dispose after the build');

// Prove the OUTPUT is correct, not merely well-shaped: execute the chunk workerd
// generated and check the value it computes. workerd forbids dynamic code
// evaluation, so this half necessarily runs in Node.
const generated = await import(
  `data:text/javascript;base64,${Buffer.from(multiModuleBuild.code).toString('base64')}`
);
assert.equal(
  generated.total,
  390,
  `workerd-generated chunk computed total=${generated.total}, expected 390`,
);
assert.equal(generated.stamp, '-transformed-by-workerd-suite');
assert.equal(generated.moduleTag, '390-transformed-by-workerd-suite');
console.log(
  `  [1/11] multi-module build       ok  (${multiModuleBuild.moduleCount} modules in chunk, ` +
    `total=${generated.total}) ${elapsed()}`,
);

// --- CASE 2: error surface -------------------------------------------------
const caught = errorSurface.caught;
assert.ok(caught, 'the unresolvable import must reject');
assert.equal(caught.isError, true, 'the rejection must be a real Error');
assert.match(caught.message, /definitely-not-resolvable/);
assert.ok(caught.errorCount >= 1, '`errors` must be populated');
assert.ok(
  caught.errorMessages.some((message) => /definitely-not-resolvable/.test(message)),
  '`errors[].message` must name the unresolved import',
);
assert.equal(caught.hasStack, true, 'the rejection must carry a stack');
// The code frame is inlined into `message` (no separate `.frame`). It keeps the
// ANSI colors the native diagnostic renders.
const plainMessage = stripVTControlCharacters(caught.message);
assert.match(plainMessage, /UNRESOLVED_IMPORT/);
assert.match(plainMessage, /fan:bad-entry\.js:1:19/, 'the code frame must carry a location');
assert.match(
  plainMessage,
  /import \{ q \} from '\.\/definitely-not-resolvable\.js';/,
  'the code frame must quote the offending source line',
);
assert.equal(errorSurface.reuse.ok, true, 'the same instance must build after a failed build');
assert.equal(errorSurface.reuse.loadedCount, 26);
assert.equal(
  errorSurface.disposed,
  true,
  'a failed build must leave the caller-owned instance disposable',
);
console.log(
  `  [2/11] error surface            ok  (${caught.errorCount} error(s), code frame ` +
    `inlined in message, ${caught.frameCount} separate .frame) ${elapsed()}`,
);

// --- CASE 3: lifecycle contracts -------------------------------------------
for (const [label, refused] of [
  ['while a build is parked in load', lifecycle.disposeWhileBuilding],
  ['from closeBundle (the bundle is still open)', lifecycle.disposeInCloseBundle],
]) {
  assert.equal(refused?.ok, false, `dispose() ${label} must be refused`);
  assert.match(
    refused.error.message,
    /Cannot dispose this workerd Rolldown instance with 1 active binding operation;/,
  );
}
assert.equal(lifecycle.slowBuild.ok, true, 'the refused dispose must not break the build');
assert.equal(lifecycle.otherInstanceAfterBuild.ok, true, 'a settled build must release the slot');
assert.equal(lifecycle.disposeAfterBuild.ok, true, 'dispose() must succeed once the build settled');
assert.equal(lifecycle.memoryBytesAfterDispose, 0, 'memoryBytes must read 0 after dispose()');
assert.equal(lifecycle.buildAfterDispose.ok, false, 'build() must reject after dispose()');
assert.match(lifecycle.buildAfterDispose.error.message, /has been disposed/);
assert.equal(lifecycle.instanceADisposed, true);
assert.equal(lifecycle.instanceBDisposed, true);
console.log(`  [3/11] lifecycle contracts      ok  ${elapsed()}`);

// --- CASE 4: concurrency and admission -------------------------------------
// Both promises fulfilling is not success: each build runs a distinct entry with
// a distinct total, checked through its own executed chunk and hook trace.
const concurrentTotals = [];
for (const [label, side, entryId, expectedTotal, expectedTag] of [
  ['first', concurrency.concurrentSameInstance.first, 'fan:entry-a.js', 1390, 'a'],
  ['second', concurrency.concurrentSameInstance.second, 'fan:entry-b.js', 2390, 'b'],
]) {
  assert.equal(side.ok, true, `${label} concurrent build failed: ${JSON.stringify(side)}`);
  assert.equal(
    side.loadedCount,
    26,
    `${label} concurrent build served ${side.loadedCount} modules, expected its whole 26-module fan`,
  );
  assert.deepEqual(
    side.entriesLoaded,
    [entryId],
    `${label} concurrent build's hooks saw entries ${JSON.stringify(side.entriesLoaded)}; ` +
      `each build must drive its OWN trace over ${entryId} alone`,
  );
  const built = await import(
    `data:text/javascript;base64,${Buffer.from(side.code).toString('base64')}`
  );
  assert.equal(built.tag, expectedTag, `${label} concurrent build returned the wrong chunk`);
  assert.equal(
    built.total,
    expectedTotal,
    `${label} concurrent chunk computed total=${built.total}, expected ${expectedTotal}`,
  );
  concurrentTotals.push(built.total);
}
assert.notEqual(
  concurrency.concurrentSameInstance.first.fileName,
  concurrency.concurrentSameInstance.second.fileName,
  'the two concurrent builds must emit their own distinctly named chunks',
);
assert.equal(
  concurrency.secondInstanceWhileActive.ok,
  false,
  'a build on a second instance must be refused while another is active',
);
assert.match(
  concurrency.secondInstanceWhileActive.error.message,
  /Another workerd Rolldown instance is currently active in this module/,
);
assert.equal(concurrency.slowBuild.ok, true, 'the parked build must still complete');
assert.equal(
  concurrency.secondInstanceAfterRelease.ok,
  true,
  'the second instance must be admitted once the slot is free',
);
console.log(
  `  [4/11] concurrency + admission  ok  (concurrent totals ${concurrentTotals.join('/')}) ` +
    `${elapsed()}`,
);

// --- CASE 5: workerd entry surface and instance handle contract ------------
assert.deepEqual(
  capabilities.instanceKeys,
  ['broken', 'dispose', 'disposed', 'memoryBytes'],
  'the instance handle must not expose the raw binding exports',
);
assert.equal(capabilities.watchExported, false, 'the workerd entry must not export watch()');
assert.deepEqual(
  capabilities.entryExports,
  ['build', 'createInstance', 'minify', 'transform'],
  'the workerd entry export surface changed',
);
assert.ok(capabilities.memoryBytes > 0);
console.log(
  `  [5/11] capabilities             ok  (exports=${capabilities.entryExports.join(',')}, ` +
    `memory=${(capabilities.memoryBytes / (1024 * 1024)).toFixed(1)}MiB) ${elapsed()}`,
);

// --- CASE 6: fire-and-forget this.load() -----------------------------------
// An un-awaited `this.load()` outlives its hook and must not fail the build.
assert.equal(fireAndForgetLoad.chunkCount, 1, 'the fire-and-forget this.load() build must succeed');
assert.equal(
  fireAndForgetLoad.awaitedCodeType,
  'string',
  'an awaited this.load() must still deliver the module info',
);
assert.equal(fireAndForgetLoad.disposed, true, 'the instance must dispose after the build');
console.log(`  [6/11] fire-and-forget load     ok  ${elapsed()}`);

// --- CASE 7: failed-build reuse --------------------------------------------
assert.equal(failedBuildReuse.unexpectedSuccess, undefined, 'the failing builds must fail');
assert.equal(failedBuildReuse.failures, 10, 'every failing build must reject');
assert.equal(
  failedBuildReuse.recoveredChunkCount,
  1,
  'the instance must still build successfully after repeated failed builds',
);
assert.equal(behavior.undisposed, 0, 'every instance the cases create must be disposed');
console.log(`  [7/11] failed-build reuse       ok  ${elapsed()}`);

// --- CASE 8: single-file transform and minify ---------------------------------
assert.equal(transformMinify.tsErrors, 0, 'the TypeScript transform must succeed');
assert.ok(
  !/: number|as number|<T>/.test(transformMinify.tsCode),
  `types survived: ${transformMinify.tsCode}`,
);
assert.ok(
  /E\[E\["A"\] = 1\]/.test(transformMinify.tsCode),
  `the enum was not lowered: ${transformMinify.tsCode}`,
);
assert.ok(
  transformMinify.jsxCode.includes('react/jsx-runtime'),
  `the automatic JSX runtime was not used: ${transformMinify.jsxCode}`,
);
assert.ok(
  !/\?\.|\?\?/.test(transformMinify.loweredCode),
  `es2019 lowering left ?. or ??: ${transformMinify.loweredCode}`,
);
assert.ok(transformMinify.badErrors > 0, 'a syntax error must be reported, not thrown');
assert.ok(
  !transformMinify.minCode.includes('first') && transformMinify.minCode.includes('export'),
  `minify did not mangle: ${transformMinify.minCode}`,
);
console.log(`  [8/11] transform + minify       ok  ${elapsed()}`);

// --- CASE 9: modules fetched over the network inside hooks ------------------
assert.equal(cdnFetch.fetches, 5, 'each CDN module must be fetched exactly once');
assert.equal(cdnStats.requests, 5, 'the fake CDN must have served exactly the five modules');
assert.ok(
  cdnStats.maxInFlight >= 2,
  `sibling imports must be fetched concurrently, saw at most ${cdnStats.maxInFlight} at once`,
);
assert.equal(cdnFetch.moduleCount, 5);
assert.equal(cdnFetch.disposed, true, 'the instance must dispose after the build');
const cdnModule = await import(
  `data:text/javascript;base64,${Buffer.from(cdnFetch.code).toString('base64')}`
);
assert.equal(cdnModule.answer, 70, `CDN bundle computed answer=${cdnModule.answer}`);
assert.equal(cdnModule.text, 'answer=70');
console.log(
  `  [9/11] modules fetched by hooks ok  (${cdnFetch.fetches} fetches, up to ${cdnStats.maxInFlight} at once, ${cdnFetch.code.length} bytes minified) ${elapsed()}`,
);

// --- CASE 10: a trap breaks only its instance ---------------------------------
// Before the trap guard the oversized build never settled: workerd cancelled
// the whole request as hung.
assert.ok(trap.oversized, 'the oversized build must reject');
assert.match(
  trap.oversized.message,
  /^The workerd Rolldown instance ran out of memory: allocating \d+ bytes failed with [\d.]+ MiB of Wasm memory in use \(maximum 10 MiB\)\. It cannot be used again: dispose\(\) it and create a new instance\.$/,
);
assert.equal(trap.causeName, 'RuntimeError');
assert.equal(trap.broken, true, 'the instance must be marked broken');
assert.equal(
  trap.waitingSameError,
  true,
  'the build waiting on it must reject with the same error',
);
assert.equal(trap.laterBuildSameError, true, 'a later build must reject with the same error');
assert.equal(trap.disposed, true, 'a broken instance must dispose');
assert.equal(trap.memoryBytesAfterDispose, 0);
assert.equal(trap.fresh.built, true, 'a new instance must build after the trap');
assert.equal(trap.fresh.disposed, true);
console.log(`  [10/11] trap breaks one instance ok ${elapsed()}`);

// --- CASE 11: one module-scope instance serves two overlapping requests -------
// The README pattern: `createInstance()` runs while the module loads, where
// workerd allows no timers, random values or I/O.
{
  const miniflare = startWorker(await readFile(moduleScopeWorkerSource, 'utf8'));
  try {
    const bodies = await Promise.all(
      [1, 2].map(async (value) =>
        responseText(await miniflare.dispatchFetch(`http://localhost/?value=${value}`)),
      ),
    );
    for (const [index, body] of bodies.entries()) {
      const built = await import(
        `data:text/javascript;base64,${Buffer.from(body).toString('base64')}`
      );
      assert.equal(built.value, index + 1, 'each request must get its own build');
      assert.equal(built.overlapped, true, 'the two builds must run at the same time');
    }
  } finally {
    await miniflare.dispose();
  }
}
console.log(`  [11/11] module-scope instance  ok  (two overlapping requests) ${elapsed()}`);

console.log(
  `\nOK: @rolldown/workerd builds, fails, disposes and admits as expected ` +
    `inside real workerd (${elapsed()})`,
);
