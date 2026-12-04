// End-to-end suite for `@rolldown/browser/workerd` inside real workerd (via
// Miniflare): multi-module build, error surface, lifecycle/admission.
//
// Runs against `packages/browser/dist`; browser-tests' prepare-fixture.mjs
// checks the packed package's `workerd` export condition.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripVTControlCharacters } from 'node:util';

import { Miniflare } from 'miniflare';

const repoRoot = fileURLToPath(new URL('../../', import.meta.url));

const args = new Map(
  process.argv
    .slice(2)
    .map((arg) => arg.split('=', 2))
    .filter((entry) => entry.length === 2),
);

const distDir = path.resolve(repoRoot, args.get('--dist') ?? 'packages/browser/dist');

// ---------------------------------------------------------------------------
// Artifact preflight: a missing artifact is a hard failure naming the command
// that builds it, never a silent skip.
const workerdEntry = path.join(distDir, 'workerd.browser.mjs');
const wasmBinary = path.join(distDir, 'rolldown-binding.wasm32-wasip1.wasm');
const workerSource = path.join(repoRoot, 'packages/workerd-tests/worker.js');

for (const [label, file] of [
  ['@rolldown/browser workerd entry', workerdEntry],
  ['single-thread WASI binary', wasmBinary],
  ['workerd suite worker', workerSource],
]) {
  if (!existsSync(file)) {
    throw new Error(
      `Missing ${label}: ${path.relative(repoRoot, file)}\n` +
        'Build it first with `just build-browser` (or, on the WASI lane, ' +
        '`just build-rolldown-wasi-single` followed by ' +
        "`vp run --filter '@rolldown/browser' build-node`).",
    );
  }
}

const workerSourceText = await readFile(workerSource, 'utf8');

/**
 * Run one request against a FRESH workerd isolate. Module names are paths
 * relative to `modulesRoot`, so the worker's sibling specifiers resolve to the
 * real dist artifacts; `contents` lets the worker source live outside `dist/`.
 */
async function dispatch(route) {
  const miniflare = new Miniflare({
    compatibilityDate: '2026-06-01',
    modulesRoot: distDir,
    modules: [
      {
        type: 'ESModule',
        path: path.join(distDir, '__rolldown-workerd-suite.js'),
        contents: workerSourceText,
      },
      { type: 'ESModule', path: workerdEntry },
      { type: 'CompiledWasm', path: wasmBinary },
    ],
  });
  try {
    const response = await miniflare.dispatchFetch(`http://localhost${route}`);
    const body = await response.text();
    assert.equal(
      response.status,
      200,
      `worker returned ${response.status}: ${body.slice(0, 2000)}`,
    );
    return JSON.parse(body);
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
assert.equal(
  multiModuleBuild.liveDelta,
  0,
  'build({wasmModule}) must dispose its private instance',
);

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
  `  [1/8] multi-module build       ok  (${multiModuleBuild.moduleCount} modules in chunk, ` +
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
assert.equal(errorSurface.disposed, true);
assert.equal(
  errorSurface.liveDelta,
  0,
  'a failed build must leave the caller-owned instance disposable',
);
// `build({ wasmModule })` owns a private instance only build() can dispose, so a
// failed build that forgets strands a whole Wasm instance in the 128 MiB isolate.
const ownedFailure = errorSurface.ownedFailure;
assert.ok(ownedFailure.caught, 'the failing build({wasmModule}) must reject');
assert.equal(ownedFailure.caught.isError, true, 'the rejection must be a real Error');
assert.match(ownedFailure.caught.message, /definitely-not-resolvable/);
assert.equal(
  ownedFailure.liveDelta,
  0,
  'a FAILED build({wasmModule}) must still dispose the private instance it created',
);
console.log(
  `  [2/8] error surface            ok  (${caught.errorCount} error(s), code frame ` +
    `inlined in message, ${caught.frameCount} separate .frame, ` +
    `failed build({wasmModule}) self-disposed) ${elapsed()}`,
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
assert.equal(lifecycle.memoryAfterDispose.ok, false, '.memory must throw after dispose()');
assert.match(lifecycle.memoryAfterDispose.error.message, /has been disposed/);
assert.equal(lifecycle.buildAfterDispose.ok, false, 'build() must reject after dispose()');
assert.match(lifecycle.buildAfterDispose.error.message, /has been disposed/);
assert.equal(lifecycle.instanceADisposed, true);
assert.equal(lifecycle.instanceBDisposed, true);
assert.equal(lifecycle.liveDelta, 0, 'the lifecycle case must leak no instance');
console.log(`  [3/8] lifecycle contracts      ok  ${elapsed()}`);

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
assert.equal(concurrency.liveDelta, 0, 'the concurrency case must leak no instance');
console.log(
  `  [4/8] concurrency + admission  ok  (concurrent totals ${concurrentTotals.join('/')}) ` +
    `${elapsed()}`,
);

// --- CASE 5: workerd entry surface and instance handle contract ------------
assert.deepEqual(
  capabilities.instanceKeys,
  ['dispose', 'disposed', 'memory', 'memoryBytes'],
  'the instance handle must not expose the raw binding exports',
);
assert.equal(capabilities.watchExported, false, 'the workerd entry must not export watch()');
assert.deepEqual(
  capabilities.entryExports,
  ['build', 'createInstance', 'getWorkerdRuntimeStats', 'minify', 'transform'],
  'the workerd entry export surface changed',
);
assert.ok(capabilities.memoryBytes > 0);
console.log(
  `  [5/8] capabilities             ok  (exports=${capabilities.entryExports.join(',')}, ` +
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
assert.equal(
  fireAndForgetLoad.liveDelta,
  0,
  'build({wasmModule}) must dispose its private instance',
);
console.log(`  [6/8] fire-and-forget load     ok  ${elapsed()}`);

// --- CASE 7: failed-build reuse --------------------------------------------
assert.equal(failedBuildReuse.unexpectedSuccess, undefined, 'the failing builds must fail');
assert.equal(failedBuildReuse.failures, 10, 'every failing build must reject');
assert.equal(
  failedBuildReuse.recoveredChunkCount,
  1,
  'the instance must still build successfully after repeated failed builds',
);
assert.equal(behavior.finalLiveInstances, behavior.baselineLiveInstances, 'an instance leaked');
console.log(`  [7/8] failed-build reuse       ok  ${elapsed()}`);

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
assert.equal(
  transformMinify.liveDelta,
  0,
  'transform({wasmModule}) must dispose its private instance',
);
console.log(`  [8/8] transform + minify       ok  ${elapsed()}`);

console.log(
  `\nOK: @rolldown/browser/workerd builds, fails, disposes and admits as expected ` +
    `inside real workerd (${elapsed()})`,
);
