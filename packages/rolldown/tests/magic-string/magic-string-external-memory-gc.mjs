import assert from 'node:assert/strict';
import { setTimeout } from 'node:timers/promises';
import { rolldown, RolldownMagicString } from 'rolldown';

// Node.js does not expose V8's `Isolate::AdjustAmountOfExternalAllocatedMemory` counter to JS
// (`v8.getHeapStatistics().external_memory` and `process.memoryUsage().external` only report
// `ArrayBuffer` `backing_store_bytes()`). The `magic-string` and `source-map` cases therefore run
// in fresh processes *without* `--expose-gc` and verify that external memory reported via N-API
// drives V8 to collect unreachable wrappers automatically.

const mode = process.argv[2];

// Observe collection via `FinalizationRegistry` rather than polling `WeakRef.deref()` between
// batches: calling `deref()` on a live `WeakRef` adds its target to V8's `KeepDuringJob` strong
// root set for the rest of that turn, pinning earlier wrappers while the next batch runs
// `napi_adjust_external_memory`.
async function expectAutomaticCollection(label, registerBatch) {
  assert.equal(globalThis.gc, undefined, `${label} must run without --expose-gc`);

  let finalized = 0;
  let registered = 0;
  const registry = new FinalizationRegistry(() => {
    finalized += 1;
  });
  const track = (obj) => {
    registry.register(obj, undefined);
    registered += 1;
  };

  // Allocate inside the synchronous `registerBatch` callback so async frame registers do not
  // retain the last temporary across `await`. Exit as soon as V8 collects at least one wrapper.
  for (let batch = 0; batch < 16 && finalized === 0; batch++) {
    registerBatch(track);
    await setTimeout(5);
  }
  for (let attempt = 0; attempt < 40 && finalized === 0; attempt++) {
    await setTimeout(25);
  }
  assert(
    finalized > 0,
    `Expected V8 external memory pressure to collect ${label} wrappers automatically (finalized=${finalized}/${registered})`,
  );
}

if (mode === 'magic-string') {
  // ~256 KiB source (~2.25 MiB native buffer including the UTF-16 mapping table).
  const largeSource = 'export const value = "' + 'x'.repeat(256 * 1024) + '";\n';
  await expectAutomaticCollection('MagicString', (track) => {
    for (let i = 0; i < 4; i++) {
      const ms = new RolldownMagicString(largeSource);
      track(ms);
      track(ms.clone());
      track(ms.snip(0, 128));
    }
  });
} else if (mode === 'source-map') {
  const mapSource = 'export const value = "' + 'x'.repeat(512 * 1024) + '";\n';
  const mapHolder = new RolldownMagicString(mapSource);
  await expectAutomaticCollection('SourceMap', (track) => {
    for (let i = 0; i < 20; i++) {
      track(mapHolder.generateMap({ includeContent: true }));
      track(mapHolder.generateDecodedMap({ includeContent: true }));
    }
  });
} else if (mode === 'handoff') {
  assert(globalThis.gc, 'handoff mode requires --expose-gc');
  const largeSource = 'export const value = "' + 'x'.repeat(256 * 1024) + '";\n';

  // 1. Validation errors in constructor and `snip`.
  for (let i = 0; i < 40; i++) {
    assert.throws(() => new RolldownMagicString(largeSource, { hires: 'invalid' }));
  }
  {
    const ms = new RolldownMagicString(largeSource);
    for (let i = 0; i < 40; i++) {
      assert.throws(() => ms.snip(largeSource.length + 10, largeSource.length + 20));
    }
  }

  // 2. `sendMagicString` transfer followed by forced GC finalization of the consumed JS wrapper.
  for (let i = 0; i < 15; i++) {
    const bundle = await rolldown({
      input: 'virt:entry.js',
      plugins: [
        {
          name: 'ms-transfer',
          resolveId: (id) => (id === 'virt:entry.js' ? id : undefined),
          load: (id) => (id === 'virt:entry.js' ? largeSource : undefined),
          transform(_code, _id, meta) {
            const ms = meta.magicString;
            ms.prepend('/* transformed */\n');
            return { code: ms };
          },
        },
      ],
    });
    await bundle.generate({ format: 'esm', sourcemap: true });
    await bundle.close();
  }
  globalThis.gc();
  await setTimeout(10);
} else {
  throw new Error(`Unknown test mode: ${String(mode)}`);
}
