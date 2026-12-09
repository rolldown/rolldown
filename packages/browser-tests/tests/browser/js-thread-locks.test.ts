// The sync plugin context methods run on the page's main thread and take locks that the wasm workers
// also take. Here a worker holds each lock while the main thread calls the method. The main thread
// may not block, so the call must busy-wait for the worker instead of trapping with "Atomics.wait
// cannot be called in this context". packages/rolldown/tests/js-thread-locks.test.ts runs the same
// cases in Node.
import { expect, test } from 'vitest';
import type { Plugin } from '@rolldown/browser';

interface LockHold {
  releaseAfter(ms: number): void;
}

interface NativeContext {
  // Debug builds only.
  __testHoldLock?(lock: string): Promise<LockHold>;
}

const HOLD_MS = 50;

test('sync plugin context methods busy-wait for a worker that holds their lock', async (ctx) => {
  const { rolldown } = await import('@rolldown/browser');
  const files: Record<string, string> = {
    '/entry.js': "import { dep } from './dep.js';\nconsole.log(dep);\n",
    '/dep.js': 'export const dep = 1;\n',
    '/emitted.js': "export default 'emitted';\n",
  };
  const waits = new Map<string, number>();
  let holdUnavailable = false;

  async function whileHeld<T>(context: unknown, lock: string, name: string, call: () => T) {
    const native = (context as { nativeContext: NativeContext }).nativeContext;
    if (!native.__testHoldLock) {
      holdUnavailable = true;
      return call();
    }
    const hold = await native.__testHoldLock(lock);
    const start = performance.now();
    hold.releaseAfter(HOLD_MS);
    const result = call();
    waits.set(name, performance.now() - start);
    return result;
  }

  let chunkRef = '';
  let assetRef = '';
  const plugin: Plugin = {
    name: 'js-thread-locks',
    resolveId(id, importer) {
      if (files[id]) return id;
      const resolved = importer && id.startsWith('./') ? `/${id.slice(2)}` : undefined;
      return resolved && files[resolved] ? resolved : null;
    },
    load(id) {
      return files[id] ?? null;
    },
    async buildStart() {
      await whileHeld(this, 'watchFiles', 'addWatchFile', () => this.addWatchFile('/watched.txt'));
      chunkRef = await whileHeld(this, 'fileEmitter', 'emitFile(chunk)', () =>
        this.emitFile({ type: 'chunk', id: '/emitted.js' }),
      );
    },
    async transform(_code, id) {
      if (id !== '/entry.js') return;
      await whileHeld(this, 'transformDependencies', 'transform addWatchFile', () =>
        this.addWatchFile('/dependency.txt'),
      );
    },
    async buildEnd() {
      const info = await whileHeld(this, 'moduleInfos', 'getModuleInfo', () =>
        this.getModuleInfo('/dep.js'),
      );
      expect(info?.id).toBe('/dep.js');
      const ids = await whileHeld(this, 'moduleInfos', 'getModuleIds', () => [
        ...this.getModuleIds(),
      ]);
      expect(ids).toEqual(expect.arrayContaining(['/entry.js', '/dep.js']));
      const sideEffects = await whileHeld(
        this,
        'moduleInfos',
        'getModuleSideEffects',
        () => this.getModuleInfo('/dep.js')!.moduleSideEffects,
      );
      expect(sideEffects).toBe(true);
      await whileHeld(this, 'moduleSideEffectsOverrides', 'setModuleSideEffects', () => {
        info!.moduleSideEffects = 'no-treeshake';
      });
      expect(this.getModuleInfo('/dep.js')!.moduleSideEffects).toBe('no-treeshake');
      assetRef = await whileHeld(this, 'fileEmitter', 'emitFile(asset)', () =>
        this.emitFile({ type: 'asset', name: 'held.txt', source: 'held' }),
      );
      const fileName = await whileHeld(this, 'fileEmitter', 'getFileName', () =>
        this.getFileName(assetRef),
      );
      expect(fileName).toMatch(/^assets\/held-.+\.txt$/);
      await whileHeld(this, 'fileEmitter', 'emitFile(prebuilt-chunk)', () =>
        this.emitFile({ type: 'prebuilt-chunk', fileName: 'prebuilt.js', code: 'export {}' }),
      );
    },
  };

  const bundle = await rolldown({ input: '/entry.js', plugins: [plugin] });
  try {
    const { output } = await bundle.generate({ format: 'esm' });
    const fileNames = output.map((file) => file.fileName);
    expect(fileNames).toEqual(expect.arrayContaining(['entry.js', 'prebuilt.js']));
    expect(fileNames.some((name) => /^emitted.*\.js$/.test(name))).toBe(true);
    expect(chunkRef).not.toBe('');
  } finally {
    await bundle.close();
  }
  if (holdUnavailable) {
    // A release build of the wasm binding has no `__testHoldLock`.
    ctx.skip();
  }
  expect([...waits.keys()].sort()).toEqual(
    [
      'addWatchFile',
      'emitFile(chunk)',
      'transform addWatchFile',
      'getModuleInfo',
      'getModuleIds',
      'getModuleSideEffects',
      'setModuleSideEffects',
      'emitFile(asset)',
      'getFileName',
      'emitFile(prebuilt-chunk)',
    ].sort(),
  );
  for (const [name, waited] of waits) {
    expect(waited, name).toBeGreaterThanOrEqual(HOLD_MS * 0.8);
  }
});
