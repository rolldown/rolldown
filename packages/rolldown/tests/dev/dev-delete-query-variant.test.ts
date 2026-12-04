import { getDevWatchOptionsForCi } from '@rolldown/test-dev-server';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import type { InputOptions, OutputOptions } from 'rolldown';
import type { DevEngine, DevOptions } from 'rolldown/experimental';
import { dev as _dev, viteLoadFallbackPlugin } from 'rolldown/experimental';
import { expect, test, vi } from 'vitest';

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
): Promise<{ dir: string; updates: string[]; engine: DevEngine; proxyId: string }> {
  const dir = path.join(import.meta.dirname, 'temp', `${name}-${crypto.randomUUID().slice(0, 8)}`);
  fs.mkdirSync(dir, { recursive: true });
  for (const [file, code] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, file), code);
  }

  const updates: string[] = [];
  const engine = await dev(
    {
      cwd: dir,
      input: './main.js',
      plugins: [viteLoadFallbackPlugin()],
      experimental: { devMode: { lazy: true } },
    },
    { dir: path.join(dir, 'dist') },
    {
      onHmrUpdates(result) {
        updates.push(
          result instanceof Error
            ? `Error: ${result.message}`
            : result.updates.map((update) => update.update.type).join(','),
        );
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
  await engine.registerClient('c1');
  const proxyId = engine.moduleGraph.getModuleIds().find((id) => id.endsWith('?rolldown-lazy=1'));
  expect(proxyId).toBeDefined();
  const payload = await engine.compileEntry(proxyId!, 'c1');
  await engine.notifyPayloadDelivered(payload.filename);
  return { dir, updates, engine, proxyId: proxyId! };
}

test(
  'deleting a file and its last import gives a patch when its ?query variant was visited',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-query-variant', onTestFinished);

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Patch'), { timeout: 10_000 });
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
    await expect(engine.compileEntry(proxyId, 'c2')).rejects.toThrow(/dep\.js/);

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
    const chunk = await engine.compileEntry(proxyId, 'c3');
    expect(chunk.code).toMatch(/value\s*=\s*2/);
  },
);

test(
  'deleting a visited plain route together with its last import gives a patch',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-plain-route', onTestFinished, {
      'main.js': "import('./dep.js');\n",
      'dep.js': 'export const value = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Patch'), { timeout: 10_000 });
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
    await vi.waitFor(() => expect(updates).toContain('Patch'), { timeout: 10_000 });

    // A tab that still runs the old code asks for the deleted route.
    await expect(engine.compileEntry(proxyId, 'c2')).rejects.toThrow(/route\.js/);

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
  'deleting a visited route gives a patch when the project path holds a #',
  { timeout: TEST_TIMEOUT },
  async ({ onTestFinished }) => {
    const { dir, updates } = await setUpVisitedRoute('dev-delete-hash#dir', onTestFinished, {
      'main.js': "import('./dep.js');\n",
      'dep.js': 'export const value = 1;\n',
    });

    fs.writeFileSync(path.join(dir, 'main.js'), "console.log('updated');\n");
    fs.unlinkSync(path.join(dir, 'dep.js'));

    await vi.waitFor(() => expect(updates).toContain('Patch'), { timeout: 10_000 });
    expect(updates.filter((update) => update.startsWith('Error'))).toEqual([]);
  },
);
