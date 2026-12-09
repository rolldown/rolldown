import { getDevWatchOptionsForCi } from '@rolldown/test-dev-server';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import type { InputOptions, ModuleInfo, OutputOptions } from 'rolldown';
import type { DevEngine, DevOptions } from 'rolldown/experimental';
import { dev as _dev } from 'rolldown/experimental';
import type * as DevRuntimeModule from 'rolldown/experimental/runtime';
import { sleep } from 'rolldown-tests/utils';
import { expect, test, vi } from 'vitest';

// `this.load` in a `transform` hook must give the module also outside a full scan.
// https://github.com/rolldown/rolldown/issues/11054

const TEST_TIMEOUT = 60_000;

function dev(
  inputOptions: InputOptions,
  outputOptions: OutputOptions,
  devOptions: DevOptions,
): Promise<DevEngine> {
  return _dev(inputOptions, outputOptions, {
    ...devOptions,
    watch: {
      ...devOptions.watch,
      watcher: {
        ...getDevWatchOptionsForCi().watcher,
        ...devOptions.watch?.watcher,
      },
    },
  });
}

// The CI poll watcher compares mtimes in whole seconds.
async function editFile(filePath: string, content: string) {
  await sleep(1000);
  fs.writeFileSync(filePath, content);
}

/** A client runtime that holds the graph rows of the output in `dir/dist`. */
async function loadOutputGraph(dir: string): Promise<DevRuntimeModule.DevRuntime> {
  const { DevRuntime }: typeof DevRuntimeModule = await import(
    import.meta.resolve('rolldown/experimental/runtime')
  );
  const runtime = new DevRuntime();
  runtime.hooks = { createModuleHotContext: () => ({}), onModuleCacheRemoval: () => {} };
  const code = fs.readFileSync(path.join(dir, 'dist', 'main.js'), 'utf8');
  for (const graph of code.match(/__rolldown_runtime__\.registerGraph\(\{[\s\S]*?\}\);/g) ?? []) {
    vm.runInThisContext(`(__rolldown_runtime__) => {\n${graph}\n}`)(runtime);
  }
  return runtime;
}

/**
 * The query of a lazy `import()` of `lazy.js` by a tab that loaded the output in `dir/dist` and
 * holds nothing else.
 */
async function lazyQuery(dir: string): Promise<string> {
  const runtime = await loadOutputGraph(dir);
  const target = [...runtime.nums.keys()].find((id) => id.endsWith('lazy.js'));
  if (target === undefined) throw new Error('the output does not name lazy.js');
  return runtime.encodeHave(new Set(), new Set([target]));
}

function createDir(label: string, files: Record<string, string>): string {
  const dir = path.join(import.meta.dirname, 'temp', `${label}-${crypto.randomUUID().slice(0, 8)}`);
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, code] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, name), code);
  }
  return dir;
}

test(
  'this.load in the HMR stage gives the module',
  { retry: 3, timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const dir = createDir('dev-hmr-this-load', {
      'main.js': `import './mid.js'`,
      'mid.js': `console.log('MID_0')`,
      'dep.js': `export const dep = 'DEP_CODE'`,
    });
    const mid = path.join(dir, 'mid.js');
    const dep = path.join(dir, 'dep.js');

    const loaded: (ModuleInfo | null)[] = [];
    const onHmrUpdates = vi.fn();
    const engine = await dev(
      {
        input: path.join(dir, 'main.js'),
        plugins: [
          {
            name: 'load-in-transform',
            // `dep.js` is not in the graph before this call.
            async transform(code, id) {
              if (id === mid && code.includes('LOAD_DEP')) {
                loaded.push(await this.load({ id: dep }));
              }
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      // No rebuild, so only the HMR stage transforms the edit.
      { rebuildStrategy: 'never', onHmrUpdates },
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await engine.run();
    await editFile(mid, `// LOAD_DEP\nconsole.log('MID_1')`);
    await expect.poll(() => onHmrUpdates.mock.calls.length).toBe(1);
    expect(onHmrUpdates.mock.calls[0][0]).not.toBeInstanceOf(Error);
    expect(loaded).toMatchObject([{ code: expect.stringContaining('DEP_CODE') }]);
  },
);

test(
  'this.load in a second HMR update gives the new code',
  { retry: 3, timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const dir = createDir('dev-hmr-this-load-twice', {
      'main.js': `import './mid.js'`,
      'mid.js': `console.log('MID_0')`,
      'dep.js': `export const dep = 'DEP_1'`,
    });
    const mid = path.join(dir, 'mid.js');
    const dep = path.join(dir, 'dep.js');

    const loaded: (string | null)[] = [];
    const onHmrUpdates = vi.fn();
    const engine = await dev(
      {
        input: path.join(dir, 'main.js'),
        plugins: [
          {
            name: 'load-in-transform',
            // A slow `load` keeps `dep.js` unparsed while `mid.js` is transformed.
            async load(id) {
              if (id === dep) await sleep(300);
              return null;
            },
            async transform(code, id) {
              if (id === mid && code.includes('LOAD_DEP')) {
                loaded.push((await this.load({ id: dep })).code);
              }
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      { rebuildStrategy: 'never', onHmrUpdates },
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await engine.run();
    await editFile(mid, `// LOAD_DEP\nconsole.log('MID_1')`);
    await expect.poll(() => onHmrUpdates.mock.calls.length).toBe(1);

    // One update that changes both files.
    await sleep(1000);
    fs.writeFileSync(dep, `export const dep = 'DEP_2'`);
    fs.writeFileSync(mid, `// LOAD_DEP\nconsole.log('MID_2')`);
    await expect.poll(() => onHmrUpdates.mock.calls.length).toBe(2);

    expect(loaded).toEqual([`export const dep = 'DEP_1'`, `export const dep = 'DEP_2'`]);
  },
);

test(
  'this.load in a lazy compile gives the module',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const dir = createDir('dev-lazy-this-load', {
      'main.js': `import('./lazy.js')`,
      'lazy.js': `export const lazy = 'LAZY'`,
      'dep.js': `export const dep = 'DEP_CODE'`,
    });
    const lazy = path.join(dir, 'lazy.js');
    const dep = path.join(dir, 'dep.js');

    const loaded: (ModuleInfo | null)[] = [];
    const engine = await dev(
      {
        input: path.join(dir, 'main.js'),
        experimental: { devMode: { lazy: true } },
        plugins: [
          {
            name: 'load-in-transform',
            // Only the lazy compile transforms `lazy.js`. `dep.js` is not in the graph before
            // this call.
            async transform(_code, id) {
              if (id === lazy) loaded.push(await this.load({ id: dep }));
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      {},
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await engine.run();
    expect(loaded).toEqual([]);

    const response = await engine.renderPatch(await lazyQuery(dir));
    expect(response.type).toBe('Patch');
    expect(loaded).toMatchObject([{ code: expect.stringContaining('DEP_CODE') }]);
  },
);

// A `?query` variant reads state that the `transform` hook of its base module writes, such as
// Vite's `htmlProxyMap`. Its `load` awaits `this.load(base)` first, so it reads the entry of this
// update. The HMR update fetches `base.js` and `base.js?variant` again, in parallel.
// With the persistent cache, the task of `base.js` reads and hashes the whole file before it runs
// its hooks. The large comment makes that slow. The variant's id is not a file, so its task skips
// the read, and its `load` runs first: `this.load` must wait for the new `base.js`, not return
// its module info of the last scan.
test.for([false, true])(
  'this.load gives a variant the base module of the same HMR update (resolveDependencies: %s)',
  { retry: 3, timeout: TEST_TIMEOUT },
  async (resolveDependencies, { onTestFinished }) => {
    const padding = `// ${'x'.repeat(8 * 1024 * 1024)}\n`;
    const dir = createDir('dev-hmr-this-load-variant', {
      'main.js': `import './base.js'\nimport { value } from './base.js?variant'\nconsole.log(value)`,
      'base.js': `${padding}export const base = 'BASE_0'\nimport.meta.hot.accept()`,
    });
    const base = path.join(dir, 'base.js');
    const variant = `${base}?variant`;

    const baseState = new Map<string, string>();
    const variantValues: (string | undefined)[] = [];
    const onHmrUpdates = vi.fn();
    const engine = await dev(
      {
        input: path.join(dir, 'main.js'),
        experimental: { devMode: true, cache: { dir: path.join(dir, 'cache') } },
        plugins: [
          {
            name: 'base-state',
            transform(code, id) {
              if (id === base) baseState.set(id, code.match(/BASE_\d+/)![0]);
            },
            async load(id) {
              if (id !== variant) return null;
              this.addWatchFile(base);
              await this.load({ id: base, resolveDependencies });
              const value = baseState.get(base);
              variantValues.push(value);
              return `export const value = 'VARIANT:${value}'\nimport.meta.hot.accept()`;
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      { rebuildStrategy: 'never', onHmrUpdates },
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    await engine.run();
    // A tab that loaded the output: every module of its graph rows ran.
    const client = await loadOutputGraph(dir);
    for (const id of client.staticImports.keys()) {
      client.registerModule(id);
    }
    expect(variantValues).toEqual(['BASE_0']);

    await editFile(base, `${padding}export const base = 'BASE_1'\nimport.meta.hot.accept()`);
    const pushes = () =>
      onHmrUpdates.mock.calls.flatMap(([result]) =>
        result instanceof Error || result.update.type !== 'Changed' ? [] : [result.update],
      );
    await expect.poll(() => pushes().length, { timeout: 20_000 }).toBe(1);
    expect(variantValues).toEqual(['BASE_0', 'BASE_1']);

    const push = pushes()[0];
    client.markStale(push.staleIds, push.gen);
    const variantRow = [...client.staticImports.keys()].find((id) => id.endsWith('?variant'));
    expect(variantRow).toBeDefined();
    const response = await engine.renderPatch(client.encodeHave(new Set([variantRow!])));
    expect(response.type).toBe('Patch');
    expect(response.type === 'Patch' && response.code).toContain('VARIANT:BASE_1');
  },
);

// A failed update marks the modules that no entry reaches any more (`fetch_when_reached`). A later
// successful update can write their module info again from the graph, which holds their code from
// before the failed update. `this.load` of such a module must fetch it again, not return that code.
test(
  'this.load fetches a module again that a failed update left unreached',
  { retry: 3, timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const dir = createDir('dev-hmr-this-load-unreached', {
      'main.js': `import './a.js'\nimport './f.js'`,
      'a.js': `export const a = 'A_0'`,
      'f.js': `console.log('F_0')`,
    });
    const main = path.join(dir, 'main.js');
    const a = path.join(dir, 'a.js');
    const f = path.join(dir, 'f.js');

    const loaded: (string | null)[] = [];
    const onHmrUpdates = vi.fn();
    const engine = await dev(
      {
        input: main,
        plugins: [
          {
            name: 'load-in-transform',
            async transform(code, id) {
              if (id === main && code.includes('LOAD_A')) {
                loaded.push((await this.load({ id: a })).code);
              }
            },
          },
        ],
      },
      { dir: path.join(dir, 'dist') },
      { rebuildStrategy: 'never', onHmrUpdates },
    );
    onTestFinished(async () => {
      await engine.close();
      if (!process.env.CI) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });
    const updateResults = () =>
      onHmrUpdates.mock.calls.map(([result]) => (result instanceof Error ? 'error' : 'ok'));

    await engine.run();
    // One update drops the import of `a.js` and breaks it. It fails: `main.js` waits in
    // `pending_rescans`, and `a.js`, which no entry reaches now, is marked.
    await sleep(1000);
    fs.writeFileSync(a, `export const a = 'A_1' +`);
    fs.writeFileSync(main, `import './f.js'`);
    await expect.poll(updateResults).toEqual(['error']);
    // This update fetches `main.js` again, so the importers of `a.js` change, and the merge writes
    // the module info of `a.js` from the graph: its code is `A_0` again.
    await editFile(f, `console.log('F_1')`);
    await expect.poll(updateResults).toEqual(['error', 'ok']);

    await editFile(main, `// LOAD_A\nimport './f.js'`);
    await expect.poll(updateResults).toEqual(['error', 'ok', 'error']);
    expect(loaded).toEqual([null]);
    expect(onHmrUpdates.mock.calls[2][0].message).toContain('a.js');
  },
);
