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

/**
 * The query of a lazy `import()` of `lazy.js` by a tab that loaded the output in `dir/dist` and
 * holds nothing else.
 */
async function lazyQuery(dir: string): Promise<string> {
  const { DevRuntime }: typeof DevRuntimeModule = await import(
    import.meta.resolve('rolldown/experimental/runtime')
  );
  const runtime = new DevRuntime();
  runtime.hooks = { createModuleHotContext: () => ({}), onModuleCacheRemoval: () => {} };
  const code = fs.readFileSync(path.join(dir, 'dist', 'main.js'), 'utf8');
  for (const graph of code.match(/__rolldown_runtime__\.registerGraph\(\{[\s\S]*?\}\);/g) ?? []) {
    vm.runInThisContext(`(__rolldown_runtime__) => {\n${graph}\n}`)(runtime);
  }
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
