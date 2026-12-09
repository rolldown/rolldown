import { getDevWatchOptionsForCi } from '@rolldown/test-dev-server';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import type { InputOptions, OutputOptions, Plugin } from 'rolldown';
import type { DevEngine, DevOptions } from 'rolldown/experimental';
import { dev as _dev, viteLoadFallbackPlugin } from 'rolldown/experimental';
import { isSingleThread } from '@tests/runtime-flavor';
import type * as DevRuntimeModule from 'rolldown/experimental/runtime';
import { expect, test as vitestTest, vi } from 'vitest';

// `dev()` needs MultiThread (`devSupported`).
const test = vitestTest.skipIf(isSingleThread);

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

// One tab per engine. It loaded the output in `dir/dist`, holds the graph rows of the routes it
// pulled, and ran nothing.
const tabs = new WeakMap<DevEngine, DevRuntimeModule.DevRuntime>();

async function tabOf(engine: DevEngine, dir: string): Promise<DevRuntimeModule.DevRuntime> {
  let tab = tabs.get(engine);
  if (!tab) {
    const { DevRuntime }: typeof DevRuntimeModule = await import(
      import.meta.resolve('rolldown/experimental/runtime')
    );
    tab = new DevRuntime();
    tab.hooks = { createModuleHotContext: () => ({}), onModuleCacheRemoval: () => {} };
    const code = fs.readFileSync(path.join(dir, 'dist', 'main.js'), 'utf8');
    for (const graph of code.match(/__rolldown_runtime__\.registerGraph\(\{[\s\S]*?\}\);/g) ?? []) {
      runInTab(graph, tab);
    }
    tabs.set(engine, tab);
  }
  return tab;
}

function runInTab(code: string, tab: DevRuntimeModule.DevRuntime): void {
  vm.runInThisContext(`(__rolldown_runtime__) => {\n${code}\n}`)(tab);
}

// Pulls the lazy route of `proxyId` for the engine's tab, and registers what the payload carries.
// The rows of a payload give numbers to the routes that the route imports.
async function visit(engine: DevEngine, dir: string, proxyId: string) {
  const tab = await tabOf(engine, dir);
  const target = path
    .relative(dir, proxyId.slice(0, -'?rolldown-lazy=1'.length))
    .split(path.sep)
    .join('/');
  if (!tab.nums.has(target)) throw new Error(`the tab has no number for ${target}`);
  const response = await engine.renderPatch(tab.encodeHave(new Set(), new Set([target])));
  if (response.type !== 'Patch') {
    throw new Error(`expected a payload, got a reload: ${response.reason}`);
  }
  runInTab(response.code, tab);
  return response;
}

// Starts a dev engine on `files` with the Vite load fallback, and records the HMR updates and
// the output errors.
async function setUpProject(
  name: string,
  onTestFinished: (fn: () => Promise<void>) => void,
  files: Record<string, string>,
  {
    lazy = false,
    plugins = [],
    devOptions = {},
  }: { lazy?: boolean; plugins?: Plugin[]; devOptions?: DevOptions } = {},
): Promise<{ dir: string; updates: string[]; outputErrors: string[]; engine: DevEngine }> {
  const dir = path.join(import.meta.dirname, 'temp', `${name}-${crypto.randomUUID().slice(0, 8)}`);
  fs.mkdirSync(dir, { recursive: true });
  for (const [file, code] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, file), code);
  }

  const updates: string[] = [];
  const outputErrors: string[] = [];
  const engine = await dev(
    {
      cwd: dir,
      input: './main.js',
      plugins: [...plugins, viteLoadFallbackPlugin()],
      experimental: lazy ? { devMode: { lazy: true } } : {},
    },
    { dir: path.join(dir, 'dist') },
    {
      ...devOptions,
      onHmrUpdates(result) {
        updates.push(result instanceof Error ? `Error: ${result.message}` : result.update.type);
      },
      onOutput(result) {
        if (result instanceof Error) {
          outputErrors.push(result.message);
        }
      },
    },
  );
  onTestFinished(async () => {
    await engine.close();
    if (!process.env.CI) {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  await engine.run();
  await engine.ensureCurrentBuildFinish();
  return { dir, updates, outputErrors, engine };
}

// By default `main.js` lazily imports `dep.js?tsr-split=component`, the way TanStack Router
// splits a route. The load fallback loads the variant from `dep.js` and watches `dep.js`. The
// route is visited, so its lazy proxy imports the variant. See rolldown#11970.
async function setUpVisitedRoute(
  name: string,
  onTestFinished: (fn: () => Promise<void>) => void,
  files: Record<string, string> = {
    'main.js': "import('./dep.js?tsr-split=component');\n",
    'dep.js': 'export const value = 1;\n',
  },
  devOptions: DevOptions = {},
): Promise<{
  dir: string;
  updates: string[];
  outputErrors: string[];
  engine: DevEngine;
  proxyId: string;
}> {
  const project = await setUpProject(name, onTestFinished, files, { lazy: true, devOptions });
  const { engine } = project;
  const proxyId = engine.moduleGraph.getModuleIds().find((id) => id.endsWith('?rolldown-lazy=1'));
  expect(proxyId).toBeDefined();
  await visit(engine, project.dir, proxyId!);
  return { ...project, proxyId: proxyId! };
}

// Saves files, and waits for the first update after the save.
async function nextUpdate(updates: string[], save: () => void): Promise<string> {
  const count = updates.length;
  save();
  await vi.waitFor(() => expect(updates.length).toBeGreaterThan(count), { timeout: 10_000 });
  return updates[count];
}

test(
  'deleting a file and its last import gives an update when its ?query variant was visited',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-query-variant', onTestFinished);

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });
    expect(updates.filter((update) => update.startsWith('Error'))).toEqual([]);
  },
);

test(
  'deleting a file whose ?query variant is still imported reports the import',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute(
      'dev-delete-query-variant-kept',
      onTestFinished,
    );

    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(
      () => expect(updates.find((update) => update.startsWith('Error'))).toContain('./dep.js'),
      { timeout: 10_000 },
    );
  },
);

test(
  'a repeat visit after the delete reports the missing file, and serves the file once it is back',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates, engine, proxyId } = await setUpVisitedRoute(
      'dev-delete-query-variant-revisit',
      onTestFinished,
    );

    fs.unlinkSync(path.join(dir, 'dep.js'));
    await vi.waitFor(
      () => expect(updates.some((update) => update.startsWith('Error'))).toBe(true),
      {
        timeout: 10_000,
      },
    );
    await expect(visit(engine, dir, proxyId)).rejects.toThrow(/dep\.js/);

    // A page asks for the route only after the update of the new file, so wait for it too.
    const updatesBeforeRestore = updates.length;
    fs.writeFileSync(path.join(dir, 'dep.js'), 'export const value = 2;\n');
    await vi.waitFor(
      () =>
        expect(
          updates.slice(updatesBeforeRestore).some((update) => !update.startsWith('Error')),
        ).toBe(true),
      { timeout: 10_000 },
    );
    const chunk = await visit(engine, dir, proxyId);
    expect(chunk.code).toMatch(/value\s*=\s*2/);
  },
);

test(
  'deleting a visited plain route together with its last import gives an update',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-plain-route', onTestFinished, {
      'main.js': "import('./dep.js');\n",
      'dep.js': 'export const value = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });
    expect(updates.filter((update) => update.startsWith('Error'))).toEqual([]);
  },
);

test(
  'a failed visit of a deleted route does not fail later updates',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    // Like a TanStack Router route file, `route.js` imports its own variant.
    const { dir, updates, engine, proxyId } = await setUpVisitedRoute(
      'dev-delete-query-variant-stale-visit',
      onTestFinished,
      {
        'main.js': "import './route.js';\n",
        'route.js': "export const load = () => import('./route.js?tsr-split=component');\n",
      },
    );

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'route.js'));
    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });

    // A tab that still runs the old code asks for the deleted route.
    await expect(visit(engine, dir, proxyId)).rejects.toThrow(/route\.js/);

    const updatesBeforeEdit = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated again');\n");
    await vi.waitFor(() => expect(updates.length).toBeGreaterThan(updatesBeforeEdit), {
      timeout: 10_000,
    });
    expect(updates.slice(updatesBeforeEdit).filter((update) => update.startsWith('Error'))).toEqual(
      [],
    );
  },
);

test(
  'deleting a visited route gives an update when the project path holds a #',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-hash#dir', onTestFinished, {
      'main.js': "import('./dep.js');\n",
      'dep.js': 'export const value = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });
    expect(updates.filter((update) => update.startsWith('Error'))).toEqual([]);
  },
);

test(
  'deleting a file that only a deleted route imported does not fail later updates',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    // A watcher can report the delete of a route folder in more than one batch.
    const { dir, updates } = await setUpVisitedRoute('dev-delete-two-batches', onTestFinished, {
      'main.js': "import('./route.js?tsr-split=component');\n",
      'route.js': "import { form } from './form.js';\nexport const route = form;\n",
      'form.js': 'export const form = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'route.js'));
    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });

    const updatesBeforeDelete = updates.length;
    fs.unlinkSync(path.join(dir, 'form.js'));
    await vi.waitFor(() => expect(updates.length).toBeGreaterThan(updatesBeforeDelete), {
      timeout: 10_000,
    });

    const updatesBeforeEdit = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated again');\n");
    await vi.waitFor(() => expect(updates.slice(updatesBeforeEdit)).toContain('Changed'), {
      timeout: 10_000,
    });
    expect(
      updates.slice(updatesBeforeDelete).filter((update) => update.startsWith('Error')),
    ).toEqual([]);
  },
);

test(
  'a rebuild after deleting a visited route does not fail later updates',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates, outputErrors, engine } = await setUpVisitedRoute(
      'dev-delete-rebuild',
      onTestFinished,
      {
        'main.js': "import('./dep.js');\n",
        'dep.js': 'export const value = 1;\n',
      },
      { rebuildStrategy: 'always' },
    );

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));
    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });

    const updatesBeforeEdit = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated again');\n");
    await vi.waitFor(() => expect(updates.slice(updatesBeforeEdit)).toContain('Changed'), {
      timeout: 10_000,
    });
    await engine.ensureLatestBuildOutput();
    expect(updates.filter((update) => update.startsWith('Error'))).toEqual([]);
    expect(outputErrors).toEqual([]);
  },
);

test(
  'a deleted entry keeps reporting the missing file until it is back',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpProject('dev-delete-entry', onTestFinished, {
      'main.js': "import './app.js';\nimport.meta.hot.accept();\n",
      'app.js': "console.log('app');\n",
    });

    expect(await nextUpdate(updates, () => fs.unlinkSync(path.join(dir, 'main.js')))).toMatch(
      /^Error: [\s\S]*Could not load main\.js/,
    );
    expect(
      await nextUpdate(updates, () =>
        fs.writeFileSync(path.join(dir, 'app.js'), "console.log('app 2');\n"),
      ),
    ).toMatch(/^Error: [\s\S]*Could not load main\.js/);

    const updatesBeforeRestore = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), "import './app.js';\nimport.meta.hot.accept();\n");
    await vi.waitFor(
      () =>
        expect(
          updates.slice(updatesBeforeRestore).some((update) => !update.startsWith('Error')),
        ).toBe(true),
      { timeout: 10_000 },
    );
  },
);

test(
  'restoring a deleted file reports the error of a broken file that it imports',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpProject('dev-delete-restore-broken', onTestFinished, {
      'main.js': "import './dep.js';\nimport.meta.hot.accept();\n",
      'dep.js': "import './util.js';\nexport const dep = 1;\n",
      'util.js': 'export const util = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), 'import.meta.hot.accept();\n');
    fs.unlinkSync(path.join(dir, 'dep.js'));
    await vi.waitFor(() => expect(updates).toContain('Changed'), { timeout: 10_000 });

    // Only the deleted `dep.js` imports `util.js`.
    expect(
      await nextUpdate(updates, () =>
        fs.writeFileSync(path.join(dir, 'util.js'), 'export const util = ;\n'),
      ),
    ).toMatch(/^Error: [\s\S]*util\.js/);

    expect(
      await nextUpdate(updates, () => {
        fs.writeFileSync(path.join(dir, 'dep.js'), "import './util.js';\nexport const dep = 2;\n");
        fs.writeFileSync(
          path.join(dir, 'main.js'),
          "import './dep.js';\nimport.meta.hot.accept();\n",
        );
      }),
    ).toMatch(/^Error: [\s\S]*util\.js/);
  },
);

test(
  'a rebuild does not fetch a deleted file that a failed build queued',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    let failBuildEnd = false;
    const { dir, updates, outputErrors, engine } = await setUpProject(
      'dev-delete-build-rescan',
      onTestFinished,
      {
        'main.js': "import './dep.js';\nimport.meta.hot.accept();\n",
        'dep.js': 'export const dep = 1;\n',
      },
      {
        plugins: [
          {
            name: 'fail-build-end-once',
            buildEnd() {
              if (failBuildEnd) {
                failBuildEnd = false;
                throw new Error('buildEnd failed');
              }
            },
          },
        ],
        devOptions: { rebuildStrategy: 'always' },
      },
    );

    // The failed build queues `dep.js` to be fetched by the next build.
    failBuildEnd = true;
    fs.writeFileSync(path.join(dir, 'dep.js'), 'export const dep = 2;\n');
    await vi.waitFor(() => expect(outputErrors).toHaveLength(1), { timeout: 10_000 });
    expect(outputErrors[0]).toContain('buildEnd failed');

    const updatesBeforeDelete = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), 'import.meta.hot.accept();\n');
    fs.unlinkSync(path.join(dir, 'dep.js'));
    await vi.waitFor(() => expect(updates.slice(updatesBeforeDelete)).toContain('Changed'), {
      timeout: 10_000,
    });

    const updatesBeforeEdit = updates.length;
    fs.writeFileSync(
      path.join(dir, 'main.js'),
      "console.log('edited');\nimport.meta.hot.accept();\n",
    );
    await vi.waitFor(() => expect(updates.slice(updatesBeforeEdit)).toContain('Changed'), {
      timeout: 10_000,
    });
    await engine.ensureLatestBuildOutput();
    expect(outputErrors).toHaveLength(1);
  },
);

test(
  'a deleted chunk that a plugin no longer emits does not fail later updates',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpProject(
      'dev-delete-emitted',
      onTestFinished,
      {
        'main.js': "// USE_WORKER\nimport './app.js';\nimport.meta.hot.accept();\n",
        'app.js': 'export const a = 1;\nimport.meta.hot.accept();\n',
        'worker.js': "console.log('worker');\n",
      },
      {
        plugins: [
          {
            name: 'emit-worker',
            transform(code, id) {
              if (id.endsWith('main.js') && code.includes('USE_WORKER')) {
                this.emitFile({ type: 'chunk', id: './worker.js' });
              }
            },
          },
        ],
      },
    );

    const updatesBeforeDelete = updates.length;
    fs.writeFileSync(path.join(dir, 'main.js'), "import './app.js';\nimport.meta.hot.accept();\n");
    fs.unlinkSync(path.join(dir, 'worker.js'));
    await vi.waitFor(() => expect(updates.length).toBeGreaterThan(updatesBeforeDelete), {
      timeout: 10_000,
    });

    const updatesBeforeEdit = updates.length;
    fs.writeFileSync(path.join(dir, 'app.js'), 'export const a = 2;\nimport.meta.hot.accept();\n');
    await vi.waitFor(() => expect(updates.slice(updatesBeforeEdit)).toContain('Changed'), {
      timeout: 10_000,
    });
    expect(
      updates.slice(updatesBeforeDelete).filter((update) => update.startsWith('Error')),
    ).toEqual([]);
  },
);

test(
  'a rebuild reports a deleted file that a hotUpdate hook kept out of the update',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    // `hotUpdate` is a dev-only hook outside the public plugin type, so the plugin is not an
    // object literal of that type.
    const suppressDep = {
      name: 'suppress-dep',
      hotUpdate({ file }: { file: string }) {
        return file.endsWith('dep.js') ? [] : undefined;
      },
    };
    const { dir, outputErrors } = await setUpProject(
      'dev-delete-hook',
      onTestFinished,
      {
        'main.js': "import './app.js';\nimport.meta.hot.accept();\n",
        'app.js': "import { dep } from './dep.js';\nconsole.log(dep);\nimport.meta.hot.accept();\n",
        'dep.js': 'export const dep = 1;\n',
      },
      {
        plugins: [suppressDep],
        devOptions: { hotUpdate: true, rebuildStrategy: 'always' },
      },
    );

    fs.unlinkSync(path.join(dir, 'dep.js'));
    await vi.waitFor(
      () => expect(outputErrors.some((error) => error.includes("'./dep.js'"))).toBe(true),
      { timeout: 10_000 },
    );
  },
);

test(
  'deleting a variant that an un-imported lazy route imports fails only one update',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates, engine } = await setUpProject(
      'dev-delete-two-lazy-routes',
      onTestFinished,
      {
        'main.js': "import('./x.js');\n",
        'x.js': "import('./dep.js?split');\n",
        'dep.js': 'export const value = 1;\n',
      },
      { lazy: true },
    );
    // The proxy of the variant exists only after the visit of `x.js`.
    for (const proxyId of [
      `${path.join(dir, 'x.js')}?rolldown-lazy=1`,
      `${path.join(dir, 'dep.js')}?split?rolldown-lazy=1`,
    ]) {
      await visit(engine, dir, proxyId);
    }

    expect(
      await nextUpdate(updates, () =>
        fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n"),
      ),
    ).toBe('Changed');
    // The update fetches `x.js`, which imports the deleted variant, so it fails. No entry reaches
    // `x.js` any more, so the failed scan does not queue it.
    expect(await nextUpdate(updates, () => fs.unlinkSync(path.join(dir, 'dep.js')))).toMatch(
      /^Error: [\s\S]*dep\.js/,
    );
    expect(
      await nextUpdate(updates, () =>
        fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated again');\n"),
      ),
    ).toBe('Changed');
  },
);
