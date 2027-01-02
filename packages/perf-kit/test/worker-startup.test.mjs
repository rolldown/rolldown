// Worker startup mode. Pinned here are the parts whose wrong answer is silent: a module
// rule that skips the entry (nothing runs, the floor reads as startup), a lab route the
// assets router answers with index.html (status 200, import never ran), coverage URLs
// that miss the output dir (a heavy module looks absent), and a top-level frame with
// line ticks that lands in "(unmapped)".

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import {
  COVERAGE_FLAGS,
  COVERAGE_MIN_WRANGLER,
  LAB_IMPORT_PATH,
  builtWorker,
  builtWorkers,
  classifyModules,
  createInstance,
  fetchText,
  globToRegExp,
  labAssetsRouting,
  loadWorkerOptions,
  resolveWorkerTools,
  versionAtLeast,
  workerDists,
  wrapperModule,
} from '../lib/worker/launch.mjs';
import {
  attributeCoverage,
  attributeProfile,
  localFile,
  packageOf,
  parseRequestSpec,
  summarizeProfile,
  summarizeWorkerStartup,
  WS_QUIET_MS,
  wsRequest,
} from '../lib/worker/measure.mjs';
import {
  evaluatingModules,
  graphChainResolver,
  shortModule,
  topLevelCalls,
  whyModule,
} from '../lib/worker/attrib.mjs';
import { attribOutDir, viteConfigShim } from '../lib/worker/config.mjs';
import { loadParseAst } from '../lib/worker/handler-imports.mjs';
import { minCut } from '../lib/min-cut.mjs';
import { entryIndices } from '../lib/module-graph.mjs';
import { indexOf, makeGraph } from './graph-fixtures.mjs';

const parseAst = await loadParseAst(import.meta.dirname);
const tmp = () => fs.mkdtempSync(path.join(os.tmpdir(), 'perf-kit-worker-'));
const write = (dir, rel, text) => {
  const file = path.join(dir, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  return file;
};

// --- module rules -----------------------------------------------------------------

test('wrangler module-rule globs match the way wrangler matches them', () => {
  assert.ok(globToRegExp('**/*.js').test('index.js'));
  assert.ok(globToRegExp('**/*.js').test('assets/a-b.js'));
  assert.ok(globToRegExp('**/*.wasm').test('assets/esbuild.wasm'));
  assert.ok(!globToRegExp('**/*.js').test('index.jsx'));
  assert.ok(!globToRegExp('*.js').test('assets/a.js'));
  assert.ok(globToRegExp('assets/*.txt').test('assets/x.txt'));
});

test('every output file a rule classifies becomes a module; maps and configs never do', () => {
  const dir = tmp();
  write(dir, 'index.js', 'export default {}');
  write(dir, 'index.js.map', '{}');
  write(dir, 'wrangler.json', '{}');
  write(dir, 'wrangler.lab.json', '{}');
  write(dir, 'assets/a.js', '');
  write(dir, 'assets/w.wasm', '');
  write(dir, 'assets/t.txt', '');
  write(dir, 'assets/data.json', '{}');
  write(dir, '.vite/manifest.json', '{}');
  const { modules, skipped } = classifyModules(dir, [{ type: 'ESModule', include: ['**/*.js'] }]);
  const byRel = Object.fromEntries(modules.map((m) => [m.rel, m.type]));
  assert.deepEqual(byRel, {
    'index.js': 'ESModule',
    'assets/a.js': 'ESModule',
    'assets/w.wasm': 'CompiledWasm',
    'assets/t.txt': 'Text',
  });
  assert.deepEqual(skipped, ['assets/data.json']);
});

test('libraries a preserveModules build writes under node_modules/.pnpm are modules too', () => {
  const dir = tmp();
  write(dir, 'index.js', 'export default {}');
  write(dir, 'node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/classic/schemas.js', '');
  write(dir, '.dev.vars', 'A=1');
  write(dir, '.vite/manifest.js', '');
  const rels = classifyModules(dir).modules.map((m) => m.rel);
  assert.deepEqual(
    rels.sort((a, b) => a.localeCompare(b)),
    ['index.js', 'node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/classic/schemas.js'],
  );
});

// --- wrapper and routing ------------------------------------------------------------

test('the timing wrapper imports the target on the lab route and forwards everything else', () => {
  const m = wrapperModule('/out', 'index.js');
  assert.ok(m.path.endsWith('__lab_wrapper.js'));
  assert.ok(m.contents.includes(`'./index.js'`) || m.contents.includes('"./index.js"'));
  assert.ok(m.contents.includes(LAB_IMPORT_PATH));
  assert.ok(m.contents.includes('handler.fetch(request, env, ctx)'));
  const cov = wrapperModule('/out', 'index.js', { coverage: true });
  assert.ok(cov.contents.includes("from 'node:inspector/promises'"));
  assert.ok(cov.contents.includes('Profiler.startPreciseCoverage'));
  assert.ok(cov.contents.includes('Profiler.takePreciseCoverage'));
});

test('lab routes are served worker-first even behind SPA assets', () => {
  const assets = {
    directory: '/out/client',
    routerConfig: { static_routing: { user_worker: ['/api/*'] } },
    assetConfig: { not_found_handling: 'single-page-application' },
  };
  const routed = labAssetsRouting(assets);
  assert.deepEqual(routed.routerConfig.static_routing.user_worker, ['/__lab/*', '/api/*']);
  assert.equal(routed.routerConfig.has_user_worker, true);
  assert.deepEqual(assets.routerConfig.static_routing.user_worker, ['/api/*']); // input untouched
  assert.deepEqual(labAssetsRouting({ directory: '/x' }).routerConfig.static_routing.user_worker, [
    '/__lab/*',
  ]);
  assert.equal(labAssetsRouting(undefined), undefined);
});

test('a run_worker_first list gets the lab route too; a boolean stays as it is', () => {
  const list = { directory: '/x', run_worker_first: ['/agents/*'] };
  assert.deepEqual(labAssetsRouting(list).run_worker_first, ['/__lab/*', '/agents/*']);
  assert.deepEqual(list.run_worker_first, ['/agents/*']); // input untouched
  assert.equal(
    labAssetsRouting({ directory: '/x', run_worker_first: true }).run_worker_first,
    true,
  );
  assert.equal('run_worker_first' in labAssetsRouting({ directory: '/x' }), false);
});

test('the coverage run makes node:inspector importable on any compatibility date', () => {
  assert.deepEqual(COVERAGE_FLAGS, [
    'nodejs_compat',
    'enable_nodejs_inspector_local_dev',
    'enable_nodejs_inspector_module',
  ]);
});

test('a ws: request spec carries the path and the optional message', () => {
  assert.deepEqual(parseRequestSpec('/api/health'), {
    ws: false,
    path: '/api/health',
    message: null,
  });
  assert.deepEqual(parseRequestSpec('ws:/agents/chat/a'), {
    ws: true,
    path: '/agents/chat/a',
    message: null,
  });
  assert.deepEqual(parseRequestSpec('ws:/agents/chat/a|{"type":"rpc","args":["a|b"]}'), {
    ws: true,
    path: '/agents/chat/a',
    message: '{"type":"rpc","args":["a|b"]}',
  });
});

test('a ws: request is timed to the last server message, and a refused upgrade reports its status', async () => {
  const listeners = {};
  const socket = {
    accepted: false,
    sent: [],
    accept() {
      this.accepted = true;
    },
    send(text) {
      this.sent.push(text);
      setTimeout(() => listeners.message({ data: 'reply-after-load' }), 20);
    },
    close() {},
    addEventListener(type, fn) {
      listeners[type] = fn;
    },
  };
  const mf = {
    dispatchFetch: async () => ({ status: 101, webSocket: socket, text: async () => '' }),
  };
  const row = await wsRequest(mf, '/agents/chat/a', 'hello');
  assert.equal(socket.accepted, true);
  assert.deepEqual(socket.sent, ['hello']);
  assert.equal(row.status, 101);
  assert.equal(row.messages, 1);
  assert.equal(row.bytes, 'reply-after-load'.length);
  assert.ok(
    row.ms >= 15 && row.ms < WS_QUIET_MS,
    `timed to the reply, not the quiet wait: ${row.ms}`,
  );
  const refused = await wsRequest(
    { dispatchFetch: async () => ({ status: 404, webSocket: null, text: async () => 'no route' }) },
    '/nope',
    null,
  );
  assert.equal(refused.status, 404);
  assert.equal(refused.text, 'no route');
});

test('the coverage floor is a wrangler version, compared numerically', () => {
  assert.equal(COVERAGE_MIN_WRANGLER, '4.108.0');
  assert.ok(versionAtLeast('4.108.0', COVERAGE_MIN_WRANGLER));
  assert.ok(versionAtLeast('4.113.0', COVERAGE_MIN_WRANGLER));
  assert.ok(versionAtLeast('5.0.0-alpha', COVERAGE_MIN_WRANGLER));
  assert.ok(!versionAtLeast('4.90.0', COVERAGE_MIN_WRANGLER));
  assert.ok(!versionAtLeast('4.9.0', COVERAGE_MIN_WRANGLER));
  assert.ok(!versionAtLeast(null, COVERAGE_MIN_WRANGLER));
});

test("an isolated install finds miniflare and workerd next to the app's wrangler", () => {
  const root = tmp();
  try {
    const store = path.join(root, 'node_modules/.bun/wrangler@4.123.0/node_modules');
    for (const [name, version] of [
      ['wrangler', '4.123.0'],
      ['miniflare', '5.0.0'],
      ['workerd', '1.20260811.1'],
    ]) {
      write(store, `${name}/package.json`, JSON.stringify({ name, version, main: 'index.js' }));
      write(store, `${name}/index.js`, '');
    }
    const app = path.join(root, 'apps/web');
    write(app, 'package.json', '{}');
    fs.mkdirSync(path.join(app, 'node_modules'), { recursive: true });
    fs.symlinkSync(path.join(store, 'wrangler'), path.join(app, 'node_modules/wrangler'), 'dir');
    const tools = resolveWorkerTools(app);
    assert.equal(
      fs.realpathSync(tools.miniflarePath),
      fs.realpathSync(path.join(store, 'miniflare/index.js')),
    );
    assert.deepEqual(tools.versions, {
      wrangler: '4.123.0',
      miniflare: '5.0.0',
      workerd: '1.20260811.1',
    });
    const bare = path.join(root, 'apps/bare');
    write(bare, 'package.json', '{}');
    assert.throws(() => resolveWorkerTools(bare), /has no wrangler/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// --- version 2 of the Cloudflare Vite plugin ----------------------------------------

const V2_WORKER = '.cloudflare/output/v1/workers/default';

// Enough of miniflare for a scan without profile and coverage. It prints the mode of each build
// it resolves the bindings of, and the assets directory of each instance.
const FAKE_MINIFLARE = `
exports.Log = class {};
exports.LogLevel = { WARN: 1 };
exports.convertV4MiniflareOptions = () => ({ workers: [{ config: {} }] });
exports.resolveLocalBindings = (env, { mode, localEnv }) => (console.log('mode', mode), localEnv);
exports.Miniflare = class {
  constructor({ workers }) { console.log('assets', workers[0].config.assets.directory); }
  dispatchFetch() { return new Response('ok'); }
  dispose() {}
};`;

/** A version 2 build in an isolated install: next to the ESM-only plugin, miniflare, workerd and vite. */
function appV2(app, { mode = 'production' } = {}) {
  const store = 'node_modules/.pnpm/plugin/node_modules';
  for (const [dir, version, code, exports] of [
    [`${store}/@cloudflare/vite-plugin`, '2.2.3', '', { '.': { import: './index.js' } }],
    [`${store}/miniflare`, '5.1.0', FAKE_MINIFLARE],
    [`${store}/workerd`, '1.20261217.1', ''],
    [`${store}/vite`, '8.4.5', 'exports.loadEnv = (mode) => ({ LOADED: mode });'],
  ]) {
    const name = dir.split('node_modules/').pop();
    write(app, `${dir}/package.json`, JSON.stringify({ name, version, exports }));
    write(app, `${dir}/index.js`, code);
  }
  write(app, 'package.json', '{}');
  fs.mkdirSync(path.join(app, 'node_modules/@cloudflare'), { recursive: true });
  fs.symlinkSync(
    path.join(app, store, '@cloudflare/vite-plugin'),
    path.join(app, 'node_modules/@cloudflare/vite-plugin'),
    'dir',
  );
  const manifest = { mainModule: 'index.js', modules: {} };
  write(app, '.cloudflare/output/v1/config.json', JSON.stringify({ buildContext: { mode } }));
  write(app, `${V2_WORKER}/worker.config.json`, JSON.stringify({ name: 'web', manifest }));
  write(app, `${V2_WORKER}/bundle/index.js`, '');
  write(app, `${V2_WORKER}/assets/index.html`, '');
}

/** Run the CLI in `cwd` with a state directory of its own. */
const runCli = (cwd, ...args) =>
  spawnSync(
    process.execPath,
    [fileURLToPath(new URL('../harness.mjs', import.meta.url)), ...args],
    {
      cwd,
      encoding: 'utf8',
      timeout: 20_000,
      env: { ...process.env, ROLLDOWN_PERF_KIT_STATE: path.join(cwd, 'state') },
    },
  );

test('a Worker is found in the output of both plugin versions, and the newer build wins', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  const latest = (named) => builtWorkers(app, workerDists(named))[0]?.dist;
  assert.equal(latest('dist'), undefined);
  const v1 = write(app, 'web/dist/worker/wrangler.json', '{}');
  write(app, 'web/dist/client/index.html', '');
  const v2 = write(app, `web/${V2_WORKER}/worker.config.json`, '{}');
  write(app, `web/${V2_WORKER}/bundle/index.js`, '');
  const [v1Dist, v2Dist] = ['web/dist', 'web/.cloudflare/output/v1/workers'];
  for (const named of [v1Dist, v2Dist, path.join(app, v1Dist)]) {
    fs.utimesSync(v1, 1000, 1000);
    fs.utimesSync(v2, 2000, 2000);
    assert.equal(path.resolve(app, latest(named)), path.join(app, v2Dist));
    fs.utimesSync(v2, 500, 500);
    assert.equal(path.resolve(app, latest(named)), path.join(app, v1Dist));
  }

  assert.deepEqual(builtWorker(path.dirname(v1)), { outDir: path.dirname(v1), configPath: v1 });
  assert.deepEqual(builtWorker(path.dirname(v2)), {
    outDir: path.join(path.dirname(v2), 'bundle'),
    configPath: v2,
  });
  assert.equal(builtWorker(path.join(app, 'web/dist/client')), null);
});

test('a remembered --dist does not hide a newer build of the other plugin version', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  write(app, 'package.json', '{}');
  const v1 = write(app, 'out/web/wrangler.json', '{"name":"web"}');
  fs.utimesSync(v1, 1000, 1000);
  assert.match(runCli(app, 'worker-scan', '--app', '.', '--dist', 'out').stdout, /target: out/);
  write(app, `${V2_WORKER}/worker.config.json`, '{"name":"web"}');
  write(app, `${V2_WORKER}/bundle/index.js`, '');
  const target = () => runCli(app, 'worker-scan').stdout.match(/target: (\S+)/)?.[1];
  assert.equal(target(), path.join(V2_WORKER, 'bundle'));
  fs.utimesSync(v1, new Date(), Date.now() / 1000 + 60);
  assert.equal(target(), path.join('out', 'web'), 'back on version 1');
});

test('a named Worker is measured even when another one has a newer build', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  write(app, 'package.json', '{}');
  const v1 = write(app, 'dist/my_worker/wrangler.json', '{"name":"my-worker"}');
  fs.utimesSync(v1, 1000, 1000);
  const v2 = write(app, `${V2_WORKER}/worker.config.json`, '{"name":"other"}');
  write(app, `${V2_WORKER}/bundle/index.js`, '');
  const scan = (...args) => runCli(app, 'worker-scan', '--app', '.', ...args).stdout;
  const [v1Target, v2Target] = [path.join('dist', 'my_worker'), path.join(V2_WORKER, 'bundle')];
  assert.ok(scan('--worker', 'my_worker').includes(`target: ${v1Target} `));
  assert.ok(!scan().includes('target: '), 'the next command keeps it');
  assert.ok(scan('--worker', 'other').includes(`target: ${v2Target} `), 'by its config name');
  assert.ok(scan('--worker', 'my-worker').includes(`target: ${v1Target} `));
  // Version 2 now builds the same Worker, in a folder with another name.
  fs.writeFileSync(v2, '{"name":"my-worker"}');
  assert.ok(scan('--worker', 'my_worker').includes(`target: ${v2Target} `));
  // Version 1 adds `CLOUDFLARE_ENV` to the name.
  fs.writeFileSync(v1, '{"name":"my-worker-staging","topLevelName":"my-worker"}');
  fs.utimesSync(v1, 1000, 1000);
  assert.ok(scan('--worker', 'my-worker-staging').includes(`target: ${v1Target} `));
  assert.ok(!scan().includes('target: '), 'the next command keeps it');
  assert.ok(scan('--worker', 'my_worker').includes(`target: ${v2Target} `));
});

test('two version 2 apps with one state directory keep their own pinned baselines', (t) => {
  const root = tmp();
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  // The state folder's name takes the end of the output path, which these two share.
  const [store, admin] = ['apps/store-customer-dashboard', 'apps/admin-customer-dashboard'];
  for (const app of [store, admin]) appV2(path.join(root, app));
  const measure = (app, ...args) => runCli(root, 'worker-measure', '--app', app, ...args).stdout;
  assert.match(measure(store, '--pin'), /baseline pinned/);
  assert.doesNotMatch(measure(store), /no pinned baseline yet/);
  assert.match(measure(admin), /no pinned baseline yet/);
});

test('the pinned copy of a version 2 build keeps its mode, and its assets stay in the app', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  appV2(app, { mode: 'staging' });
  assert.match(runCli(app, 'worker-measure', '--app', '.', '--pin').stdout, /baseline pinned/);
  const later = runCli(app, 'worker-scan', '--no-profile', '--no-coverage').stdout;
  assert.deepEqual(later.match(/^mode .*/gm), ['mode staging', 'mode staging']);
  const assets = path.join(app, V2_WORKER, 'assets');
  assert.deepEqual([...new Set(later.match(/^assets .*/gm))], [`assets ${assets}`]);
});

test('a config shim that this version did not write is kept, and named, until --force', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  appV2(app);
  write(app, 'vite.config.ts', 'export default {};');
  const shim = write(app, 'perf-kit.vite.config.ts', '// from an older perf-kit');
  const stopped = runCli(app, 'worker-config', '--app', '.');
  assert.equal(stopped.status, 1);
  assert.match(stopped.stderr, /an older perf-kit wrote it, or it was edited[\s\S]*--force/);
  assert.equal(fs.readFileSync(shim, 'utf8'), '// from an older perf-kit');
  assert.match(runCli(app, 'worker-scan', '--app', '.').stdout, /WARNING: perf-kit\.vite\.config/);

  assert.equal(runCli(app, 'worker-config', '--app', '.', '--force').status, 0);
  assert.equal(fs.readFileSync(shim, 'utf8'), viteConfigShim('vite.config.ts'));
  assert.equal(runCli(app, 'worker-config', '--app', '.').status, 0);
});

test('the runtime of version 2 is the miniflare the plugin brings, without wrangler', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  appV2(app);
  const tools = resolveWorkerTools(app, path.join(app, V2_WORKER, 'worker.config.json'));
  assert.equal(
    tools.miniflarePath,
    fs.realpathSync(path.join(app, 'node_modules/.pnpm/plugin/node_modules/miniflare/index.js')),
  );
  assert.deepEqual(tools.versions, {
    '@cloudflare/vite-plugin': '2.2.3',
    miniflare: '5.1.0',
    workerd: '1.20261217.1',
  });
});

test('worker.config.json reaches miniflare whole; the wrapper drops what lives in the main module', async (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  const env = { ROOM: { type: 'durable-object', workerName: 'web', exportName: 'Room' } };
  const exports = { Room: { type: 'durable-object', storage: 'sqlite', container: 'Box' } };
  const configPath = write(
    app,
    `${V2_WORKER}/worker.config.json`,
    JSON.stringify({
      name: 'web',
      compatibilityDate: '2026-12-01',
      compatibilityFlags: ['nodejs_compat'],
      env,
      exports,
      assets: { notFoundHandling: 'single-page-application' },
      manifest: {
        type: 'partial',
        mainModule: 'index.js',
        modules: { 'add.wasm': { type: 'wasm' } },
      },
    }),
  );
  write(app, '.cloudflare/output/v1/config.json', '{"buildContext":{"mode":"staging"}}');
  write(app, `${V2_WORKER}/assets/index.html`, '');
  write(app, '.dev.vars', 'TOKEN=secret');

  const started = [];
  class Miniflare {
    ready = Promise.resolve();
    constructor({ workers }) {
      started.push(workers[0].config);
    }
  }
  const tools = {
    appDir: app,
    load: async () => {},
    miniflare: {
      Log: class {},
      LogLevel: { WARN: 1 },
      Miniflare,
      resolveLocalBindings: (bindings, { devVars, localEnv }) => ({
        ...bindings,
        ...devVars,
        ...localEnv,
      }),
    },
    vite: { loadEnv: (mode, dir) => ({ LOADED: `${mode} ${dir}` }) },
    toOptions: ({ name, compatibilityFlags }) => ({
      workers: [{ config: { name, compatibilityFlags } }],
    }),
  };
  const { workerOptions, main, fallback } = loadWorkerOptions(tools, configPath);
  assert.equal(main, 'index.js');
  assert.equal(fallback, null);
  assert.equal(workerOptions.compatibilityDate, '2026-12-01');

  const outDir = path.join(app, V2_WORKER, 'bundle');
  write(outDir, 'index.js', '');
  const ctx = {
    tools,
    workerOptions,
    outDir,
    mainName: main,
    modules: [{ rel: main, type: 'ESModule' }],
    stderr: { handleRuntimeStdio: () => {} },
  };
  await createInstance(ctx, { plain: true });
  await createInstance(ctx, { extraFlags: ['extra'] });
  const [plain, wrapper] = started;
  assert.equal(plain.name, 'web', 'its Durable Object bindings name it');
  assert.deepEqual(plain.exports, { Room: { type: 'durable-object', storage: 'sqlite' } });
  assert.deepEqual(plain.env, { ...env, TOKEN: 'secret', LOADED: `staging ${app}` });
  assert.equal(plain.assets.directory, path.join(app, V2_WORKER, 'assets'));
  assert.equal(plain.assets.notFoundHandling, 'single-page-application');
  assert.equal(wrapper.name, 'lab');
  assert.deepEqual(wrapper.exports, {});
  assert.deepEqual(wrapper.compatibilityFlags, ['nodejs_compat', 'extra']);
  assert.deepEqual(wrapper.assets.runWorkerFirst, ['/__lab/*']);
});

// --- timing summary -----------------------------------------------------------------

test('app startup is the main import minus the empty-import floor, never negative', () => {
  const s = summarizeWorkerStartup({
    floor: [2.0, 2.4, 2.2].map((ms) => ({ ms, bootMs: 40 })),
    main: [34.0, 35.0, 34.6].map((ms) => ({ ms, bootMs: 45 })),
  });
  assert.equal(s.runs, 3);
  assert.equal(s.metrics['worker.startup_ms'], 34.6);
  assert.equal(s.metrics['worker.boot_floor_ms'], 2.2);
  assert.equal(s.metrics['worker.app_startup_ms'], 32.4);
  assert.equal(s.metrics['worker.instance_boot_ms'], 45);
  assert.equal(s.guard.allRunsCompleted, true);
  assert.equal(s.guard.spreadPct, 2.9);
  const flat = summarizeWorkerStartup({
    floor: [3].map((ms) => ({ ms, bootMs: 1 })),
    main: [2].map((ms) => ({ ms, bootMs: 1 })),
  });
  assert.equal(flat.metrics['worker.app_startup_ms'], 0);
});

// --- a two-source chunk with a sourcemap, shared by the coverage and profile tests -------

// line 1 maps to source 0, line 2 to source 1 ("AAAA" = [0,0,0,0]; "ACAA" = [0,+1,0,0]).
function chunkFixture(dir, { sources = ['../src/a.ts', '../node_modules/lib/b.js'] } = {}) {
  write(dir, 'index.js', 'a();\nb();\n');
  write(
    dir,
    'index.js.map',
    JSON.stringify({ version: 3, sources, names: [], mappings: 'AAAA;ACAA' }),
  );
  write(dir, 'wrangler.json', JSON.stringify({ main: 'index.js' }));
  return dir;
}

test('coverage URLs resolve onto the output dir whether bare, file:// or from another directory', () => {
  const dir = chunkFixture(tmp());
  assert.equal(localFile('index.js', dir), path.join(dir, 'index.js'));
  assert.equal(localFile(`file://${path.join(dir, 'index.js')}`, dir), path.join(dir, 'index.js'));
  assert.equal(
    localFile('file:///somewhere/else/dist/worker/index.js', dir),
    path.join(dir, 'index.js'),
  );
  assert.equal(localFile('node-internal:events', dir), null);
  assert.equal(localFile('missing.js', dir), null);
});

test('coverage attribution: executed bytes per source, idle bytes, cold list and package view', () => {
  const dir = chunkFixture(tmp());
  const result = [
    {
      scriptId: '1',
      url: 'index.js',
      functions: [
        {
          functionName: '',
          ranges: [{ startOffset: 0, endOffset: 10, count: 1 }],
          isBlockCoverage: true,
        },
        {
          functionName: 'b',
          ranges: [{ startOffset: 5, endOffset: 10, count: 0 }],
          isBlockCoverage: true,
        },
      ],
    },
    { scriptId: '2', url: 'node-internal:events', functions: [] },
    { scriptId: '3', url: `file://${path.join(dir, '__lab_wrapper.js')}`, functions: [] },
  ];
  const cov = attributeCoverage(result, { outDir: dir });
  assert.deepEqual(cov.runtimeScripts, ['node-internal:events']);
  const bySource = Object.fromEntries(cov.modules.map((m) => [m.source, m]));
  assert.equal(bySource['../src/a.ts'].readyBytes, 5);
  assert.equal(bySource['../src/a.ts'].totalBytes, 5);
  assert.equal(bySource['../node_modules/lib/b.js'].readyBytes, 0);
  assert.equal(bySource['../node_modules/lib/b.js'].idleBytes, 5);
  assert.equal(cov.totals.readyBytes, 5);
  assert.equal(cov.totals.totalBytes, 10);
  assert.equal(cov.idle[0].source, '../node_modules/lib/b.js');
  assert.deepEqual(
    cov.packages.map((p) => [p.pkg, p.totalBytes, p.readyBytes]),
    [
      ['(app)', 5, 5],
      ['lib', 5, 0],
    ],
  );
  assert.equal(packageOf('../node_modules/@scope/pkg/dist/x.js'), '@scope/pkg');
  assert.equal(packageOf('../node_modules/a/node_modules/b/x.js'), 'b');
});

test('profile attribution splits a top-level frame by its line ticks and maps other chunks too', () => {
  const dir = chunkFixture(tmp());
  write(dir, 'assets/other.js', 'c();\n');
  write(
    dir,
    'assets/other.js.map',
    JSON.stringify({ version: 3, sources: ['../../src/c.ts'], names: [], mappings: 'AAAA' }),
  );
  const profile = {
    startTime: 0,
    endTime: 6000,
    nodes: [
      {
        id: 1,
        callFrame: { functionName: '(root)', url: '', lineNumber: -1, columnNumber: -1 },
        children: [2, 3, 4],
      },
      {
        id: 2,
        callFrame: {
          functionName: '',
          url: `file://${path.join(dir, 'index.js')}`,
          lineNumber: -1,
          columnNumber: -1,
        },
        positionTicks: [
          { line: 1, ticks: 3 },
          { line: 2, ticks: 1 },
        ],
      },
      {
        id: 3,
        callFrame: {
          functionName: 'c',
          url: `file://${path.join(dir, 'assets/other.js')}`,
          lineNumber: 0,
          columnNumber: 0,
        },
      },
      {
        id: 4,
        callFrame: {
          functionName: '(garbage collector)',
          url: '',
          lineNumber: -1,
          columnNumber: -1,
        },
      },
    ],
    samples: [2, 2, 2, 2, 3, 4],
    timeDeltas: [1000, 1000, 1000, 1000, 1000, 1000],
  };
  const prof = attributeProfile(profile, { outDir: dir, mainName: 'index.js' });
  const byBucket = Object.fromEntries(prof.rows.map((r) => [r.bucket, r.ms]));
  assert.equal(byBucket['../src/a.ts'], 3);
  assert.equal(byBucket['../node_modules/lib/b.js'], 1);
  assert.equal(byBucket['../../src/c.ts'], 1);
  assert.equal(byBucket['(engine: gc)'], 1);
  assert.equal(prof.ownership.appMs, 5);
  assert.equal(prof.ownership.engineMs, 1);
  const summary = summarizeProfile(profile);
  assert.deepEqual(summary, {
    windowMs: 6,
    sampledMs: 6,
    activeMs: 6,
    gcMs: 1,
    programMs: 0,
    idleMs: 0,
    samples: 6,
  });
});

test('a missing sourcemap yields the summary and no rows, not a crash', () => {
  const dir = tmp();
  write(dir, 'index.js', 'a();\n');
  const profile = {
    startTime: 0,
    endTime: 1000,
    nodes: [{ id: 1, callFrame: { functionName: '(root)', url: '' } }],
    samples: [1],
    timeDeltas: [1000],
  };
  const prof = attributeProfile(profile, { outDir: dir, mainName: 'index.js' });
  assert.equal(prof.rows, null);
  assert.equal(prof.missingSourcemap, true);
  assert.equal(prof.summary.samples, 1);
});

test('an entry with no map of its own still maps the chunks it re-exports from', () => {
  const dir = tmp();
  write(dir, 'index.js', "export { t as default } from './assets/entry.js';\n");
  write(dir, 'assets/entry.js', 'c();\n');
  write(
    dir,
    'assets/entry.js.map',
    JSON.stringify({ version: 3, sources: ['../../src/c.ts'], names: [], mappings: 'AAAA' }),
  );
  const frame = { functionName: 'c', url: `file://${path.join(dir, 'assets/entry.js')}` };
  const profile = {
    startTime: 0,
    endTime: 2000,
    nodes: [
      { id: 1, callFrame: { functionName: '(root)', url: '' }, children: [2] },
      { id: 2, callFrame: { ...frame, lineNumber: 0, columnNumber: 0 } },
    ],
    samples: [2, 2],
    timeDeltas: [1000, 1000],
  };
  const prof = attributeProfile(profile, { outDir: dir, mainName: 'index.js' });
  assert.equal(prof.missingSourcemap, false);
  assert.deepEqual(
    prof.rows.map((r) => [r.bucket, r.ms]),
    [['../../src/c.ts', 2]],
  );
  assert.equal(prof.ownership.appMs, 2);
});

// --- attribution build: CPU by evaluating module -----------------------------------------

test('evaluating-module attribution charges a library frame to the root-most app module on the stack', () => {
  const dir = tmp();
  write(dir, 'worker/index.js', '');
  write(dir, 'node_modules/zod/core.js', '');
  write(dir, '_virtual/_rolldown/runtime.js', '');
  const url = (rel) => `file://${path.join(dir, rel)}`;
  const profile = {
    startTime: 0,
    endTime: 4000,
    nodes: [
      { id: 1, callFrame: { functionName: '(root)', url: '' }, children: [2, 5] },
      {
        id: 2,
        callFrame: {
          functionName: '',
          url: url('worker/index.js'),
          lineNumber: -1,
          columnNumber: -1,
        },
        children: [3],
      },
      {
        id: 3,
        callFrame: {
          functionName: 'init',
          url: url('node_modules/zod/core.js'),
          lineNumber: 10,
          columnNumber: 2,
        },
        children: [4],
      },
      {
        id: 4,
        callFrame: {
          functionName: '__esm',
          url: url('_virtual/_rolldown/runtime.js'),
          lineNumber: 1,
          columnNumber: 1,
        },
      },
      { id: 5, callFrame: { functionName: '(garbage collector)', url: '' } },
    ],
    samples: [3, 3, 4, 5],
    timeDeltas: [1000, 1000, 1000, 1000],
  };
  const out = evaluatingModules(profile, { outDir: dir });
  assert.deepEqual(
    out.rows.map((r) => [r.module, r.ms]),
    [
      ['worker/index.js', 3],
      ['(gc)', 1],
    ],
  );
  assert.deepEqual(
    out.pairs.map((p) => [p.pair, p.ms]),
    [['worker/index.js -> zod/core.js', 2]],
  );
  assert.equal(out.self.find((s) => s.file === 'node_modules/zod/core.js').ms, 2);
});

// --- the static side: roots and the why view ---------------------------------------------

function classGraph() {
  // entry -> ClassModule (a Durable Object class) -> heavy lib; entry -> small helper
  return makeGraph(
    [
      {
        id: 'worker/index.ts',
        bytes: 100,
        imports: [
          [1, false],
          [3, false],
        ],
      },
      { id: 'worker/agents/ThinkAgent.ts', bytes: 1000, imports: [[2, false]] },
      { id: 'just-bash/dist/bundle.js', bytes: 1_000_000, imports: [] },
      { id: 'worker/util.ts', bytes: 50, imports: [] },
    ],
    ['worker/index.ts'],
  );
}

test('with the class module as a root, the min cut lands below it instead of at the entry', () => {
  const graph = classGraph();
  const lib = indexOf(graph, 'just-bash/dist/bundle.js');
  const cls = indexOf(graph, 'worker/agents/ThinkAgent.ts');
  const withoutRoot = minCut(graph, lib);
  assert.equal(withoutRoot.flow, 1);
  const withRoot = minCut(graph, lib, [], [...entryIndices(graph), cls]);
  assert.deepEqual(withRoot.cutEdges, [{ from: cls, to: lib }]);
});

test('why: direct importers and the chain from the entry', () => {
  const graph = classGraph();
  const why = whyModule(graph, indexOf(graph, 'just-bash/dist/bundle.js'));
  assert.equal(why.module, 'just-bash/dist/bundle.js');
  assert.deepEqual(
    why.importers.map((i) => i.module),
    ['worker/agents/ThinkAgent.ts'],
  );
  assert.deepEqual(why.chain, ['worker/index.ts', 'worker/agents/ThinkAgent.ts']);
});

test('why: the chain holds only real static imports', () => {
  // main -> a, b -> shared -> lib. The dominator of shared is main, which only loads it dynamically.
  const graph = makeGraph(
    [
      {
        id: 'src/main.js',
        bytes: 10,
        imports: [
          [1, false],
          [2, false],
          [3, true],
          [5, true],
        ],
      },
      { id: 'src/a.js', bytes: 10, imports: [[3, false]] },
      { id: 'src/b.js', bytes: 10, imports: [[3, false]] },
      { id: 'src/shared.js', bytes: 10, imports: [[4, false]] },
      { id: 'src/lib.js', bytes: 10, imports: [] },
      { id: 'src/lazy.js', bytes: 10, imports: [] },
    ],
    ['src/main.js'],
  );
  const main = indexOf(graph, 'src/main.js');
  assert.equal(graph.modules[indexOf(graph, 'src/shared.js')].idom, main);
  const chain = ['src/main.js', 'src/a.js', 'src/shared.js'];
  assert.deepEqual(whyModule(graph, indexOf(graph, 'src/lib.js')).chain, chain);
  assert.deepEqual(graphChainResolver(graph)('src/lib.js'), chain);
  assert.deepEqual(whyModule(graph, main).chain, []);
  assert.deepEqual(whyModule(graph, indexOf(graph, 'src/lazy.js')).chain, []);
});

// Reports keep the NUL prefix of a virtual id; an escaped `\0` in an id must print the same.
for (const [form, virtual] of [
  ['a NUL prefix', '\0virtual:bridge'],
  ['an escaped \\0 prefix', '\\0virtual:bridge'],
]) {
  test(`why and worker attribution keep virtual hops in a shared import chain (${form})`, (t) => {
    const graph = makeGraph(
      [
        { id: 'a-entry.js', bytes: 10, imports: [[2, false]] },
        { id: 'b-entry.js', bytes: 10, imports: [[3, false]] },
        { id: virtual, bytes: 10, imports: [[4, false]] },
        { id: 'b-bridge.js', bytes: 10, imports: [[4, false]] },
        { id: 'z-bridge.js', bytes: 10, imports: [[5, false]] },
        { id: 'shared.js', bytes: 10 },
      ],
      ['a-entry.js', 'b-entry.js'],
    );
    assert.deepEqual(graphChainResolver(graph)('shared.js'), [
      'a-entry.js',
      virtual,
      'z-bridge.js',
    ]);

    const dir = tmp();
    t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
    const report = write(dir, 'module-graph.json', JSON.stringify(graph));
    const cli = fileURLToPath(new URL('../harness.mjs', import.meta.url));
    const run = spawnSync(process.execPath, [cli, 'why', 'shared.js', '--report', report], {
      cwd: dir,
      encoding: 'utf8',
      timeout: 20_000,
    });
    assert.equal(run.status, 0, run.stderr);
    // Both forms print as the two characters `\0`.
    const shown = ['a-entry.js', '\\0virtual:bridge', 'z-bridge.js', 'shared.js'].join(' -> ');
    assert.ok(run.stdout.includes(`chain from the entry: ${shown}`), run.stdout);
  });
}

// --- the config shim ---------------------------------------------------------------------

test('the config shim puts the report on every environment and keeps the attribution build apart', () => {
  const shim = viteConfigShim('vite.config.ts');
  assert.ok(shim.includes("import base from './vite.config';"));
  assert.ok(shim.includes("mode: 'report'"));
  assert.ok(!shim.includes('reportDir'));
  assert.ok(shim.includes("name !== 'client'"));
  assert.ok(shim.includes('preserveModules: true'));
  assert.ok(shim.includes('ROLLDOWN_PERF_KIT_WORKER_ONLY'));
});

test('the attribution build empties only its own folder', async (t) => {
  const app = tmp();
  write(app, 'node_modules/vite/package.json', '{"name":"vite","main":"index.mjs"}');
  write(
    app,
    'node_modules/vite/index.mjs',
    'export const mergeConfig = (base, config) => ({ ...base, ...config });',
  );
  write(app, 'node_modules/rolldown/package.json', '{"name":"rolldown","version":"1.2.16"}');
  write(app, 'node_modules/rolldown/dist/index.d.ts', "type M = { mode?: 'full' | 'report' };");
  write(app, 'vite.config.mjs', 'export default {};');
  const shim = viteConfigShim('vite.config.mjs').replace("'./vite.config'", "'./vite.config.mjs'");
  const file = write(app, 'shim.mjs', stripTypeScriptTypes(shim));
  const { default: load } = await import(pathToFileURL(file).href);
  t.after(() => delete process.env.ROLLDOWN_PERF_KIT_ATTRIB);

  process.env.ROLLDOWN_PERF_KIT_ATTRIB = '1';
  const attrib = await load({});
  assert.equal(attrib.build.emptyOutDir, false);
  const { outDir, emptyOutDir } = attrib.plugins.at(-1).configEnvironment.handler('ssr', {}).build;
  assert.deepEqual({ outDir, emptyOutDir }, { outDir: 'dist-attrib/ssr', emptyOutDir: true });

  delete process.env.ROLLDOWN_PERF_KIT_ATTRIB;
  assert.equal((await load({})).build, undefined);
});

test('the worker-only rebuild puts back the assets field the Cloudflare plugin drops', () => {
  const shim = viteConfigShim('vite.config.ts');
  assert.ok(shim.includes("name: 'perf-kit:keep-assets'"));
  assert.ok(shim.includes("order: 'post'"));
  assert.ok(shim.includes('savedAssets.set(file, assets)'));
  assert.ok(shim.includes('config.assets = assets'));
});

test(
  'the attribution build keeps a CommonJS default export that another file imports',
  { skip: !parseAst },
  async () => {
    const hook = viteConfigShim('vite.config.ts')
      .match(/generateBundle\(_options: any[\s\S]*?\n {8}\}/)[0]
      .replace('_options: any, bundle: Record<string, any>', '_options, bundle')
      .replace('Set<string>', 'Set');
    const file = write(
      tmp(),
      'hook.mjs',
      `import path from 'node:path';\nconst attrib = true;\nexport default { ${hook} };\n`,
    );
    const { default: plugin } = await import(pathToFileURL(file).href);
    const names = ['server', 'named', 'lazy', 'both'];
    const chunks = [
      {
        fileName: 'lib/a.js',
        code: `import server_default, { require_server } from "../dep/server.js";
import { require_named } from "../dep/named.js";
import { require_both } from "../dep/both.js";
const sample = \`
import named_default from "../dep/named.js";
\`;
`,
        isEntry: true,
        imports: ['dep/server.js', 'dep/named.js', 'dep/both.js'],
        dynamicImports: ['dep/lazy.js', 'dep/both.js', 'lib/route.js'],
      },
      {
        fileName: 'lib/route.js',
        code: `import named_default, { require_named } from "../dep/named.js";
`,
        imports: ['dep/named.js'],
        dynamicImports: [],
      },
      ...names.map((name) => ({
        fileName: `dep/${name}.js`,
        code: `var require_${name} = () => {};\nexport default require_${name}();\n`,
        imports: [],
        dynamicImports: [],
      })),
    ];
    plugin.generateBundle.call(
      { parse: parseAst },
      {},
      Object.fromEntries(chunks.map((c) => [c.fileName, Object.assign(c, { type: 'chunk' })])),
    );
    const kept = chunks.filter((c) => c.code.includes('export default')).map((c) => c.fileName);
    assert.deepEqual(kept, ['dep/server.js', 'dep/lazy.js']);
  },
);

test('the config shim checks the rolldown vite uses, not an older copy at the app root', async () => {
  const app = tmp();
  write(app, 'node_modules/vite/package.json', '{"name":"vite"}');
  write(app, 'node_modules/rolldown/package.json', '{"name":"rolldown","version":"1.0.0"}');
  write(app, 'node_modules/rolldown/dist/index.d.ts', 'export {};');
  const nested = 'node_modules/vite/node_modules/rolldown';
  write(app, `${nested}/package.json`, '{"name":"rolldown","version":"1.2.16"}');
  write(app, `${nested}/dist/index.d.ts`, "type M = { mode?: 'full' | 'report' };");
  const check = viteConfigShim('vite.config.ts')
    .match(/function assertReportMode\(\) \{[\s\S]*?\n\}\n/)[0]
    .replace('stack.pop()!', 'stack.pop()');
  const file = write(
    app,
    'check.mjs',
    `import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
${check}
assertReportMode();
`,
  );
  await import(pathToFileURL(file).href);
});

test('the attribution build leaves the version 2 output alone', async (t) => {
  const app = tmp();
  t.after(() => {
    delete process.env.ROLLDOWN_PERF_KIT_ATTRIB;
    fs.rmSync(app, { recursive: true, force: true });
  });
  write(app, 'package.json', '{"type":"module"}');
  write(app, 'node_modules/vite/package.json', '{"name":"vite","exports":{".":"./index.js"}}');
  write(app, 'node_modules/vite/index.js', 'export const mergeConfig = (base, own) => own;');
  write(app, 'node_modules/rolldown/package.json', '{"name":"rolldown","version":"1.3.0"}');
  write(app, 'node_modules/rolldown/dist/index.d.ts', "type M = { mode?: 'full' | 'report' };");
  write(app, 'vite.config.js', 'export default {};');
  const shim = write(
    app,
    'perf-kit.vite.config.mjs',
    stripTypeScriptTypes(viteConfigShim('vite.config.js')).replace(
      "'./vite.config'",
      "'./vite.config.js'",
    ),
  );
  process.env.ROLLDOWN_PERF_KIT_ATTRIB = '1';
  const { default: config } = await import(pathToFileURL(shim).href);
  const plugin = (await config({})).plugins.find((p) => p.name === 'perf-kit');
  assert.equal(plugin.configEnvironment.order, 'post');
  const outDirFor = (name, outDir) =>
    plugin.configEnvironment.handler(name, { build: { outDir } }).build.outDir;
  assert.equal(outDirFor('ssr', path.join(app, V2_WORKER, 'bundle')), 'dist-attrib/default/bundle');
  assert.equal(outDirFor('web', 'dist/web'), 'dist-attrib/web');
  assert.equal(outDirFor('client', path.join(app, V2_WORKER, 'assets')), undefined);

  const plugins = ['build-output', 'build-output-clean', 'other'].map((name) => ({
    name: `vite-plugin-cloudflare:${name}`,
    buildApp: () => {},
  }));
  plugin.configResolved({ plugins });
  assert.deepEqual(
    plugins.filter((p) => p.buildApp).map((p) => p.name),
    ['vite-plugin-cloudflare:other'],
  );
});

test('every instance gets the same private, empty dev registry', async () => {
  const options = [];
  class Miniflare {
    ready = Promise.resolve();
    constructor(opts) {
      options.push(opts);
    }
  }
  const main = { rel: 'index.js' };
  const ctx = {
    tools: {
      load: async () => {},
      miniflare: { Log: class {}, LogLevel: { WARN: 1 }, Miniflare },
      toOptions: (flat) => flat,
    },
    workerOptions: {},
    outDir: tmp(),
    mainName: main.rel,
    modules: [main],
    stderr: { handleRuntimeStdio: () => {} },
  };
  await createInstance(ctx, { plain: true });
  await createInstance(ctx, { plain: true });
  const [first, second] = options.map((o) => o.unsafeDevRegistryPath);
  assert.equal(first, second);
  assert.deepEqual(fs.readdirSync(first), []);
});

test('a redirect comes back as the answer and is not followed', async () => {
  let init;
  const mf = {
    dispatchFetch: async (_url, options) => {
      init = options;
      return new Response('moved', { status: 302, headers: { location: 'https://example.com/' } });
    },
  };
  assert.deepEqual(await fetchText(mf, '/old'), { status: 302, text: 'moved' });
  assert.equal(init.redirect, 'manual');
});

test('a scan of a build without the report ends with the command that adds it', (t) => {
  const app = tmp();
  t.after(() => fs.rmSync(app, { recursive: true, force: true }));
  const install = (name, code) => {
    write(app, `node_modules/${name}/package.json`, JSON.stringify({ name, version: '4.108.0' }));
    write(app, `node_modules/${name}/index.js`, code);
  };
  install(
    'wrangler',
    "exports.unstable_getMiniflareWorkerOptions = () => ({ workerOptions: {}, main: 'index.js' });",
  );
  install(
    'miniflare',
    `exports.Log = class {};
exports.LogLevel = {};
exports.Miniflare = class { dispatchFetch() { return new Response('ok'); } dispose() {} };`,
  );
  install('rolldown', '');
  write(app, 'node_modules/rolldown/dist/index.d.ts', "type M = { mode?: 'full' | 'report' };");
  write(app, 'package.json', '{}');
  write(app, 'dist/web/wrangler.json', '{}');
  write(app, 'dist/web/index.js', '');
  const cli = fileURLToPath(new URL('../harness.mjs', import.meta.url));
  const run = spawnSync(
    process.execPath,
    [cli, 'worker-scan', '--app', '.', '--no-profile', '--no-coverage'],
    {
      cwd: app,
      encoding: 'utf8',
      timeout: 20_000,
      env: { ...process.env, ROLLDOWN_PERF_KIT_STATE: path.join(app, 'state') },
    },
  );
  assert.equal(run.status, 0, run.stderr);
  assert.match(run.stdout, /no module-graph\.json for this worker: `.* worker-config --app/);
});

test('worker-attrib finds the attribution build named after the environment', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'perf-kit-attrib-'));
  try {
    // TanStack Start: environment `ssr`, regular output `dist/server`.
    fs.mkdirSync(path.join(root, 'ssr'));
    fs.writeFileSync(path.join(root, 'ssr', 'wrangler.json'), '{}');
    assert.equal(attribOutDir(root, 'server'), path.join(root, 'ssr'));
    // A directory that matches the worker name wins.
    fs.mkdirSync(path.join(root, 'server'));
    fs.writeFileSync(path.join(root, 'server', 'wrangler.json'), '{}');
    assert.equal(attribOutDir(root, 'server'), path.join(root, 'server'));
    // Two candidates and no match: keep the worker name, so the caller's error names it.
    assert.equal(attribOutDir(root, 'worker'), path.join(root, 'worker'));
    // No attribution build at all.
    assert.equal(
      attribOutDir(path.join(root, 'missing'), 'server'),
      path.join(root, 'missing', 'server'),
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('a library call at module scope shows by name, charged to the module whose top level makes it', () => {
  const dir = tmp();
  write(dir, 'index.js', '');
  write(dir, 'node_modules/.pnpm/sdk@1.0.0/node_modules/sdk/dist/src.js', '');
  write(dir, 'node_modules/zod/core.js', '');
  const url = (rel) => `file://${path.join(dir, rel)}`;
  const frame = (functionName, rel, lineNumber) => ({
    functionName,
    url: rel ? url(rel) : '',
    lineNumber,
    columnNumber: 0,
  });
  const profile = {
    nodes: [
      { id: 1, callFrame: frame('(root)', null, -1), children: [2] },
      { id: 2, callFrame: frame('', 'index.js', -1), children: [3] },
      {
        id: 3,
        callFrame: frame(
          'preloadSchemas',
          'node_modules/.pnpm/sdk@1.0.0/node_modules/sdk/dist/src.js',
          41,
        ),
        children: [4],
      },
      { id: 4, callFrame: frame('build', 'node_modules/zod/core.js', 9) },
    ],
    // Three samples inside the warm-up (one in the call, two below it), one in index.js itself.
    samples: [3, 4, 4, 2],
    timeDeltas: [1000, 1000, 1000, 1000],
  };
  const fileOf = (u) => (u ? path.relative(dir, new URL(u).pathname) : null);
  const calls = topLevelCalls(profile, { fileOf });
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], {
    module: 'index.js',
    fn: 'preloadSchemas',
    at: 'node_modules/.pnpm/sdk@1.0.0/node_modules/sdk/dist/src.js:42',
    source: null,
    ms: 3,
  });
  assert.equal(shortModule(calls[0].at), 'sdk/dist/src.js:42');
  assert.equal(
    shortModule('../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/core.js'),
    'zod/v4/core/core.js',
  );
  assert.equal(shortModule('src/server.ts'), 'src/server.ts');
});
