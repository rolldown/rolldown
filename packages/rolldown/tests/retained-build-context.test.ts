// Rollup lets a plugin keep a build hook's context and call it later: vite's
// `vite:watch-package-data` binds `this.addWatchFile` in `buildStart` and calls
// it from `resolveId`. Threadless WASI frees hook boxes eagerly, so these cases
// fail if a build-scoped context box is released before the build call settles,
// including at the native cache invalidation that `write()` fires before
// `writeBundle`.
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import {
  type ModuleInfo,
  type OutputChunk,
  type PluginContext,
  type RenderedChunk,
  rolldown,
} from 'rolldown';
import { expect, test } from 'vitest';

const ENTRY_ID = 'virt:entry.js';
const DEP_ID = 'virt:dep.js';
const MODULES: Record<string, string> = {
  [ENTRY_ID]: `import { value } from '${DEP_ID}';\nconsole.log(value);\n`,
  [DEP_ID]: 'export const value = 42;\n',
};

test('a `buildStart`-bound plugin context still works from `resolveId`', async () => {
  let boundAddWatchFile: ((id: string) => void) | undefined;
  const watched: string[] = [];
  let lateCallError: unknown;

  const bundle = await rolldown({
    input: ENTRY_ID,
    plugins: [
      {
        name: 'retained-build-context',
        buildStart() {
          boundAddWatchFile = this.addWatchFile.bind(this);
        },
        resolveId(id) {
          if (!(id in MODULES)) return;
          try {
            boundAddWatchFile!(`${id}.watched`);
            watched.push(id);
          } catch (error) {
            lateCallError = error;
          }
          return id;
        },
        load: (id) => MODULES[id],
      },
    ],
  });
  const { output } = await bundle.generate({ format: 'esm' });
  await bundle.close();

  expect(lateCallError).toBeUndefined();
  // Guards the premise: a resolveId that never ran would pass vacuously.
  expect(watched).toEqual([ENTRY_ID, DEP_ID]);
  expect(output[0].code).toContain('42');
});

// Read `watchFiles` before `close()`: closing clears the native set.
for (const bindingHook of ['buildStart', 'buildEnd'] as const) {
  test(`a \`${bindingHook}\`-bound plugin context still works from \`writeBundle\` under \`write()\``, async () => {
    let boundAddWatchFile: ((id: string) => void) | undefined;
    let lateCallError: unknown;
    let writeBundleRan = false;
    const watchedId = `virt:${bindingHook}.watched`;
    function bindAddWatchFile(this: { addWatchFile: (id: string) => void }) {
      boundAddWatchFile = this.addWatchFile.bind(this);
    }

    const outDir = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-retained-build-context-'));
    try {
      const bundle = await rolldown({
        input: ENTRY_ID,
        plugins: [
          {
            name: 'retained-build-context',
            buildStart: bindingHook === 'buildStart' ? bindAddWatchFile : undefined,
            buildEnd: bindingHook === 'buildEnd' ? bindAddWatchFile : undefined,
            resolveId: (id) => (id in MODULES ? id : undefined),
            load: (id) => MODULES[id],
            writeBundle() {
              writeBundleRan = true;
              try {
                boundAddWatchFile!(watchedId);
              } catch (error) {
                lateCallError = error;
              }
            },
          },
        ],
      });
      const { output } = await bundle.write({ format: 'esm', dir: outDir });
      const watchFiles = await bundle.watchFiles;
      await bundle.close();

      expect(lateCallError).toBeUndefined();
      // Guards the premise: a writeBundle that never ran would pass vacuously.
      expect(writeBundleRan).toBe(true);
      // `addWatchFile` resolves the id against `cwd`, which defaults to `process.cwd()`.
      expect(watchFiles).toContain(nodePath.resolve(watchedId));
      expect(output[0].code).toContain('42');
    } finally {
      await rm(outDir, { recursive: true, force: true });
    }
  });
}

test('a kept plugin context throws once its build has finished', async () => {
  let kept: Pick<PluginContext, 'getModuleIds' | 'emitFile' | 'parse' | 'meta'> | undefined;
  const bundle = await rolldown({
    input: ENTRY_ID,
    plugins: [
      {
        name: 'retained-build-context',
        resolveId(id) {
          kept ??= {
            getModuleIds: this.getModuleIds.bind(this),
            emitFile: this.emitFile.bind(this),
            parse: this.parse.bind(this),
            meta: this.meta,
          };
          return id in MODULES ? id : undefined;
        },
        load: (id) => MODULES[id],
        buildEnd() {
          expect([...kept!.getModuleIds()].sort()).toEqual([DEP_ID, ENTRY_ID].sort());
        },
      },
    ],
  });
  await bundle.generate({ format: 'esm' });
  await bundle.close();

  const finished = 'This plugin context can no longer be used because its build has finished';
  expect(() => kept!.getModuleIds()).toThrow(finished);
  expect(() => kept!.emitFile({ type: 'asset', fileName: 'late.txt', source: '' })).toThrow(
    finished,
  );
  // These do not need the build.
  expect(kept!.parse('let a = 1').type).toBe('Program');
  expect(kept!.meta.watchMode).toBe(false);
});

test('a plugin has one context per build, as in Rollup', async () => {
  const contexts = new Set<unknown>();
  const builds: Set<unknown>[] = [];
  const bundle = await rolldown({
    input: ENTRY_ID,
    plugins: [
      {
        name: 'one-context',
        buildStart() {
          contexts.add(this);
        },
        resolveId(id) {
          contexts.add(this);
          return id in MODULES ? id : undefined;
        },
        load: (id) => MODULES[id],
        moduleParsed() {
          contexts.add(this);
        },
        buildEnd() {
          contexts.add(this);
        },
        renderChunk() {
          contexts.add(this);
          return null;
        },
        generateBundle() {
          contexts.add(this);
          builds.push(new Set(contexts));
          contexts.clear();
        },
      },
    ],
  });
  await bundle.generate({ format: 'esm' });
  await bundle.generate({ format: 'esm' });
  await bundle.close();

  expect(builds.map((build) => build.size)).toEqual([1, 1]);
  expect([...builds[0]][0]).not.toBe([...builds[1]][0]);
});

test('build data that hooks got can be read until the build finishes', async () => {
  const finished = 'This data can no longer be read because its build has finished';
  let chunk: RenderedChunk | undefined;
  let output: OutputChunk | undefined;
  let info: ModuleInfo | undefined;
  let chunkName: string | undefined;
  let chunkFileNameInGenerateBundle: string | undefined;
  const bundle = await rolldown({
    input: ENTRY_ID,
    plugins: [
      {
        name: 'keep-build-data',
        resolveId: (id) => (id in MODULES ? id : undefined),
        load: (id) => MODULES[id],
        moduleParsed(moduleInfo) {
          if (moduleInfo.id !== DEP_ID) return;
          info = moduleInfo;
          expect(info.code).toBe(MODULES[DEP_ID]);
        },
        renderChunk(_code, renderedChunk) {
          chunk = renderedChunk;
          chunkName = chunk.name;
          return null;
        },
        generateBundle(_options, bundle) {
          // Kept from `renderChunk`, read for the first time in a later hook of the same build.
          chunkFileNameInGenerateBundle = chunk!.fileName;
          output = Object.values(bundle).find((item) => item.type === 'chunk');
          expect(output!.code).toContain('42');
        },
      },
    ],
  });
  await bundle.generate({ format: 'esm' });
  await bundle.close();

  expect(chunkFileNameInGenerateBundle).toBe(output!.fileName);
  // A value read during the build stays readable. Others need the build.
  expect(chunk!.name).toBe(chunkName);
  expect(() => chunk!.exports).toThrow(finished);
  expect(() => Object.values(chunk!.modules)[0].code).toThrow(finished);
  expect(output!.code).toContain('42');
  expect(() => output!.map).toThrow(finished);
  expect(info!.code).toBe(MODULES[DEP_ID]);
  expect(() => info!.importers).toThrow(
    'This plugin context can no longer be used because its build has finished',
  );
});
