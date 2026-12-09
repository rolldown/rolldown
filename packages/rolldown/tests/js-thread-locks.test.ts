// The sync plugin context methods run on the JS thread and take locks that workers also take. Here
// a worker holds each lock while the JS thread calls the method, so the call must wait for the
// worker and still give the right result. In a browser page that wait must be a busy-wait; the same
// cases run there in packages/browser-tests.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { importRolldownBinding } from '@tests/load-binding';
import { isSingleThread } from '@tests/runtime-flavor';
import { rolldown } from 'rolldown';
import type { Plugin } from 'rolldown';
import { afterEach, beforeEach, expect, test } from 'vitest';

interface LockHold {
  releaseAfter(ms: number): void;
}

interface NativeContext {
  __testHoldLock(lock: string): Promise<LockHold>;
  markNotCacheable(reason: string): void;
}

// `__testHoldLock` exists in debug builds only. A CurrentThread runtime has no worker to hold it.
const canHoldLocks =
  typeof (await importRolldownBinding()).BindingTestLockHold === 'function' && !isSingleThread;

const HOLD_MS = 50;

/** Runs `call` on the JS thread while a worker holds `lock` for `HOLD_MS` more milliseconds. */
async function whileHeld<T>(
  waits: Map<string, number>,
  context: unknown,
  lock: string,
  name: string,
  call: () => T,
): Promise<T> {
  const native = (context as { nativeContext: NativeContext }).nativeContext;
  const hold = await native.__testHoldLock(lock);
  const start = performance.now();
  hold.releaseAfter(HOLD_MS);
  const result = call();
  waits.set(name, performance.now() - start);
  return result;
}

function expectEveryCallWaited(waits: Map<string, number>, names: string[]) {
  expect([...waits.keys()].sort()).toEqual([...names].sort());
  for (const [name, waited] of waits) {
    expect(waited, name).toBeGreaterThanOrEqual(HOLD_MS * 0.8);
  }
}

let root: string;

beforeEach(() => {
  root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-js-thread-locks-')));
});

afterEach(() => {
  fs.rmSync(root, { recursive: true, force: true });
});

test.runIf(canHoldLocks)(
  'sync plugin context methods wait for a worker that holds their lock',
  async () => {
    const waits = new Map<string, number>();
    const watched = path.join(root, 'watched.txt');
    const dependency = path.join(root, 'dependency.txt');
    const entry = path.join(root, 'entry.js');
    const dep = path.join(root, 'dep.js');
    fs.writeFileSync(entry, `import { dep } from './dep.js';\nconsole.log(dep);\n`);
    fs.writeFileSync(dep, `export const dep = 1;\n`);
    let chunkRef = '';
    let assetRef = '';
    let prebuiltRef = '';
    let chunkFileName = '';
    const plugin: Plugin = {
      name: 'js-thread-locks',
      resolveId(id) {
        if (id === 'emitted') return '\0emitted';
      },
      load(id) {
        if (id === '\0emitted') return `export default 'emitted';`;
      },
      async buildStart() {
        await whileHeld(waits, this, 'watchFiles', 'addWatchFile', () =>
          this.addWatchFile(watched),
        );
        chunkRef = await whileHeld(waits, this, 'fileEmitter', 'emitFile(chunk)', () =>
          this.emitFile({ type: 'chunk', id: 'emitted' }),
        );
      },
      async transform(_code, id) {
        if (id !== entry) return;
        await whileHeld(waits, this, 'transformDependencies', 'transform addWatchFile', () =>
          this.addWatchFile(dependency),
        );
      },
      async buildEnd() {
        const info = await whileHeld(waits, this, 'moduleInfos', 'getModuleInfo', () =>
          this.getModuleInfo(dep),
        );
        expect(info?.id).toBe(dep);
        const ids = await whileHeld(waits, this, 'moduleInfos', 'getModuleIds', () => [
          ...this.getModuleIds(),
        ]);
        expect(ids).toEqual(expect.arrayContaining([entry, dep]));
        const sideEffects = await whileHeld(
          waits,
          this,
          'moduleInfos',
          'getModuleSideEffects',
          () => this.getModuleInfo(dep)!.moduleSideEffects,
        );
        expect(sideEffects).toBe(true);
        await whileHeld(waits, this, 'moduleSideEffectsOverrides', 'setModuleSideEffects', () => {
          info!.moduleSideEffects = 'no-treeshake';
        });
        expect(this.getModuleInfo(dep)!.moduleSideEffects).toBe('no-treeshake');
        assetRef = await whileHeld(waits, this, 'fileEmitter', 'emitFile(asset)', () =>
          this.emitFile({ type: 'asset', name: 'held.txt', source: 'held' }),
        );
        const fileName = await whileHeld(waits, this, 'fileEmitter', 'getFileName', () =>
          this.getFileName(assetRef),
        );
        expect(fileName).toMatch(/^assets\/held-.+\.txt$/);
        prebuiltRef = await whileHeld(waits, this, 'fileEmitter', 'emitFile(prebuilt-chunk)', () =>
          this.emitFile({ type: 'prebuilt-chunk', fileName: 'prebuilt.js', code: 'export {}' }),
        );
      },
      generateBundle() {
        chunkFileName = this.getFileName(chunkRef);
        expect(this.getFileName(prebuiltRef)).toBe('prebuilt.js');
      },
    };

    const bundle = await rolldown({ input: entry, cwd: root, plugins: [plugin] });
    try {
      const { output } = await bundle.generate({ format: 'esm' });
      expect(output.map((file) => file.fileName)).toEqual(
        expect.arrayContaining([chunkFileName, 'prebuilt.js']),
      );
      expect(chunkFileName).toMatch(/emitted.*\.js$/);
      expect(output.find((file) => file.type === 'asset')?.fileName).toMatch(/held-.+\.txt$/);
      expect(await bundle.watchFiles).toEqual(expect.arrayContaining([watched, dependency]));
    } finally {
      await bundle.close();
    }
    expectEveryCallWaited(waits, [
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
    ]);
  },
);

test.runIf(canHoldLocks)(
  'persistent cache recording waits for a worker that holds the recorder',
  async () => {
    const waits = new Map<string, number>();
    const main = path.join(root, 'main.js');
    fs.writeFileSync(main, 'console.log(1);\n');
    // An old `mtime`, so the persistent cache records the module.
    const old = new Date(Date.now() - 10_000);
    fs.utimesSync(main, old, old);
    const plugin: Plugin = {
      name: 'js-thread-locks-recorder',
      load: {
        cache: true,
        async handler(id) {
          if (id !== main) return;
          const native = (this as unknown as { nativeContext: NativeContext }).nativeContext;
          await whileHeld(waits, this, 'cacheRecorder', 'recordLog', () => this.info('recorded'));
          await whileHeld(waits, this, 'cacheRecorder', 'markNotCacheable', () =>
            native.markNotCacheable('test'),
          );
        },
      },
    };
    const logs: string[] = [];
    const bundle = await rolldown({
      input: main,
      cwd: root,
      plugins: [plugin],
      experimental: { cache: { dir: path.join(root, 'cache') } },
      onLog(_level, log) {
        logs.push(log.message);
      },
    });
    try {
      await bundle.generate({ format: 'esm' });
    } finally {
      await bundle.close();
    }
    expect(logs).toEqual(expect.arrayContaining([expect.stringContaining('recorded')]));
    expectEveryCallWaited(waits, ['recordLog', 'markNotCacheable']);
  },
);
