import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import type { InputOptions, OutputChunk, OutputOptions, Plugin } from 'rolldown';
import { rolldown } from 'rolldown';
import { describe, expect, onTestFinished, test } from 'vitest';

const RUNTIME_ID = '\0rolldown/runtime.js';

// Forces standalone runtime placement in split builds via Rule 0's plugin-modified check without
// changing runtime behavior.
const forceStandaloneRuntimePlugin: Plugin = {
  name: 'force-standalone-runtime',
  transform(code, id) {
    if (id === RUNTIME_ID) {
      return `${code}\n/* standalone */\n`;
    }
    return null;
  },
};

interface BuildResult {
  dir: string;
  sourceDir: string;
  chunks: OutputChunk[];
  runtimeChunk: OutputChunk | undefined;
  isStandaloneRuntime: boolean;
}

async function buildProject(
  files: Record<string, string>,
  entries: Record<string, string>,
  options: {
    input?: Omit<InputOptions, 'cwd' | 'input'>;
    output?: OutputOptions;
  } = {},
): Promise<BuildResult> {
  const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-runtime-placement-'));
  onTestFinished(() => rm(dir, { recursive: true, force: true }));

  const sourceDir = path.join(dir, 'src');
  const outDir = path.join(dir, 'dist');
  await mkdir(sourceDir, { recursive: true });
  await Promise.all(
    Object.entries(files).map(async ([rel, code]) => {
      const full = path.join(sourceDir, rel);
      await mkdir(path.dirname(full), { recursive: true });
      await writeFile(full, code);
    }),
  );

  const format = options.output?.format ?? 'esm';
  const ext = format === 'cjs' ? 'cjs' : 'mjs';
  const build = await rolldown({
    cwd: sourceDir,
    input: entries,
    ...options.input,
  });
  let chunks: OutputChunk[];
  try {
    const generated = await build.write({
      format,
      entryFileNames: `[name].${ext}`,
      chunkFileNames: `[name]-[hash].${ext}`,
      ...options.output,
      ...(options.output?.file
        ? { file: path.join(outDir, options.output.file) }
        : { dir: outDir }),
    });
    chunks = generated.output.filter((item): item is OutputChunk => item.type === 'chunk');
  } finally {
    await build.close();
  }

  const runtimeChunk = chunks.find((chunk) => chunk.moduleIds.includes(RUNTIME_ID));
  const isStandaloneRuntime =
    runtimeChunk !== undefined &&
    runtimeChunk.moduleIds.length === 1 &&
    runtimeChunk.moduleIds[0] === RUNTIME_ID;

  return { dir: outDir, sourceDir, chunks, runtimeChunk, isStandaloneRuntime };
}

const RUNNER_SCRIPT = `
  import { createRequire } from 'node:module';
  import { pathToFileURL } from 'node:url';
  const require = createRequire(import.meta.url);
  globalThis.__log = [];
  const results = [];
  for (const file of JSON.parse(process.argv[1])) {
    try {
      const mod = file.endsWith('.cjs') ? require(file) : await import(pathToFileURL(file).href);
      const value = typeof mod.run === 'function' ? await mod.run() : mod.value ?? mod;
      results.push({ ok: true, keys: Object.keys(mod).sort(), value, log: [...globalThis.__log] });
    } catch (error) {
      results.push({ ok: false, message: error?.message ?? String(error), log: [...globalThis.__log] });
    }
  }
  console.log(JSON.stringify(results));
`;

function runEntries(dir: string, files: string[]): unknown {
  const fullPaths = files.map((file) => path.join(dir, file));
  return JSON.parse(
    execFileSync(
      process.execPath,
      ['--input-type=module', '-e', RUNNER_SCRIPT, JSON.stringify(fullPaths)],
      {
        encoding: 'utf8',
        timeout: 10_000,
      },
    ),
  );
}

describe('runtime placement policy', () => {
  test('drops the runtime completely when no helper demand remains', async () => {
    const built = await buildProject(
      {
        'reexport.js': "export * from 'ext-lib';\n",
        'main.js': "export * from './reexport.js';\n",
      },
      { main: './main.js' },
      { input: { external: ['ext-lib'] } },
    );
    expect(built.runtimeChunk).toBeUndefined();
    expect(built.chunks).toHaveLength(1);
  });

  test.each(['esm', 'cjs'] as const)(
    'Rule 1: folds runtime into a single executable chunk (%s)',
    async (format) => {
      const built = await buildProject(
        {
          'dep.js': 'export const a = 1;\nexport const b = 2;\n',
          'main.js':
            "import * as ns from './dep.js';\nexport const value = Object.keys(ns).sort().join(',');\n",
        },
        { main: './main.js' },
        { output: { format } },
      );
      expect(built.chunks).toHaveLength(1);
      expect(built.runtimeChunk?.name).toBe('main');
      expect(built.isStandaloneRuntime).toBe(false);
      const ext = format === 'cjs' ? 'cjs' : 'mjs';
      expect(runEntries(built.dir, [`main.${ext}`])).toEqual([
        { ok: true, keys: ['value'], value: 'a,b', log: [] },
      ]);
    },
  );

  test('DevTools reports only the live chunk after the runtime folds', async () => {
    const sessionId = 'runtime-placement';
    const built = await buildProject(
      {
        'dep.cjs': 'module.exports = 42;',
        'main.js': "import dep from './dep.cjs'; export default dep;",
      },
      { main: './main.js' },
      { input: { devtools: { sessionId } } },
    );
    const log = await readFile(
      path.join(built.sourceDir, 'node_modules/.rolldown', sessionId, 'logs.json'),
      'utf8',
    );
    const graph = log
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line))
      .find((event) => event.action === 'ChunkGraphReady');
    expect(graph.chunks).toHaveLength(1);
    expect(graph.chunks[0].modules).toContain(RUNTIME_ID);
    expect(graph.chunks[0].imports).toEqual([]);
  });

  test('Rule 1: output.file keeps the entry and runtime bindings from node:module', async () => {
    const built = await buildProject(
      {
        'main.js': `
          import { builtinModules } from 'node:module';
          export const value = [builtinModules.includes('path'), typeof require('node:path').join];
        `,
      },
      { main: './main.js' },
      { input: { platform: 'node' }, output: { file: 'bundle.mjs' } },
    );
    expect(built.chunks).toHaveLength(1);
    expect(built.runtimeChunk?.imports).toEqual(['node:module', 'node:path']);
    expect(runEntries(built.dir, ['bundle.mjs'])).toEqual([
      { ok: true, keys: ['value'], value: [true, 'function'], log: [] },
    ]);
  });

  test.each(['esm', 'cjs'] as const)(
    'Rule 2: folds runtime into a sole leaf consumer (%s)',
    async (format) => {
      const built = await buildProject(
        {
          'dep.cjs': 'module.exports = { value: 42 };\n',
          'lazy.js': "import dep from './dep.cjs';\nexport const value = dep.value;\n",
          'main.js': "export const run = async () => (await import('./lazy.js')).value;\n",
        },
        { main: './main.js' },
        { output: { format } },
      );
      expect(built.isStandaloneRuntime).toBe(false);
      expect(built.runtimeChunk?.name).toBe('lazy');
      expect(built.chunks).toHaveLength(2);
      const ext = format === 'cjs' ? 'cjs' : 'mjs';
      expect(runEntries(built.dir, [`main.${ext}`])).toEqual([
        { ok: true, keys: ['run'], value: 42, log: [] },
      ]);
    },
  );

  test.each([
    { format: 'esm', effect: false, standalone: false },
    { format: 'esm', effect: true, standalone: true },
    { format: 'cjs', effect: true, standalone: false },
  ] as const)(
    'Rule 2: a shared leaf before the sole consumer, $format, effect $effect',
    async ({ format, effect, standalone }) => {
      const built = await buildProject(
        {
          'shared.js': `${effect ? "globalThis.__log.push('shared');" : ''}export const tag = "shared";`,
          'dep.cjs': 'module.exports = { n: 7 };\n',
          'lazy.js':
            "import { tag } from './shared.js';\nimport dep from './dep.cjs';\nexport const value = `${tag}:${dep.n}`;\n",
          'main.js':
            "import { tag } from './shared.js';\nexport const run = async () => `${tag}|${(await import('./lazy.js')).value}`;\n",
        },
        { main: './main.js' },
        { output: { format } },
      );
      expect(built.isStandaloneRuntime).toBe(standalone);
      expect(built.chunks).toHaveLength(standalone ? 4 : 3);
      const ext = format === 'cjs' ? 'cjs' : 'mjs';
      expect(runEntries(built.dir, [`main.${ext}`])).toEqual([
        { ok: true, keys: ['run'], value: 'shared|shared:7', log: effect ? ['shared'] : [] },
      ]);
    },
  );

  test.each(['esm', 'cjs'] as const)(
    'Rule 2: only CJS can host the runtime before an arbitrary external dependency (%s)',
    async (format) => {
      const built = await buildProject(
        {
          'dep.cjs': 'module.exports = { ok: true };\n',
          'lazy.js':
            "import path from 'path';\nimport dep from './dep.cjs';\nexport const value = [typeof path.join, dep.ok];\n",
          'main.js': "export const run = async () => (await import('./lazy.js')).value;\n",
        },
        { main: './main.js' },
        { input: { external: ['path'] }, output: { format } },
      );
      expect(built.isStandaloneRuntime).toBe(format === 'esm');
      expect(built.chunks).toHaveLength(format === 'esm' ? 3 : 2);
      const ext = format === 'cjs' ? 'cjs' : 'mjs';
      expect(runEntries(built.dir, [`main.${ext}`])).toEqual([
        { ok: true, keys: ['run'], value: ['function', true], log: [] },
      ]);
    },
  );

  test.each(['esm', 'cjs'] as const)(
    'a dynamic CJS entry keeps its factory without a back edge to the main entry (%s)',
    async (format) => {
      const files = {
        'main.js': `
          export const run = async () => {
            const first = await import('./lazy.cjs');
            const second = await import('./lazy.cjs');
            return [first.default.value, first.default === second.default];
          };
        `,
        'lazy.cjs': "globalThis.__log.push('lazy'); module.exports = { value: 42 };",
      };
      const built = await buildProject(
        files,
        { main: './main.js' },
        { output: { format, sourcemap: true } },
      );
      expect(built.chunks).toHaveLength(2);
      expect(built.runtimeChunk?.name).toBe('main');
      expect(built.runtimeChunk?.code).not.toContain('__commonJSMin');
      const lazy = built.chunks.find((chunk) => chunk.name === 'lazy')!;
      expect(lazy.imports).toEqual([]);
      expect(built.chunks.find((chunk) => chunk.isEntry)?.exports).toEqual(['run']);
      const ext = format === 'cjs' ? 'cjs' : 'mjs';
      expect(runEntries(built.dir, [`main.${ext}`])).toEqual([
        { ok: true, keys: ['run'], value: [42, true], log: ['lazy'] },
      ]);
    },
  );

  test('a dynamic ESM wrapper in CJS output initializes once without importing the entry', async () => {
    const built = await buildProject(
      {
        'main.js': `
          import { load } from './lib.cjs';
          export const run = async () => {
            globalThis.__log.push('run');
            return [(await load()).value, (await load()).value];
          };
        `,
        'lib.cjs': "exports.load = () => import('./lazy.js');",
        'lazy.js': "globalThis.__log.push('lazy'); export const value = 100;",
      },
      { main: './main.js' },
      { output: { format: 'cjs' } },
    );
    expect(built.chunks).toHaveLength(2);
    expect(built.runtimeChunk?.name).toBe('main');
    expect(built.runtimeChunk?.code).not.toContain('__esmMin');
    expect(built.chunks.find((chunk) => chunk.name === 'lazy')?.imports).toEqual([]);
    expect(runEntries(built.dir, ['main.cjs'])).toEqual([
      { ok: true, keys: ['run'], value: [100, 100], log: ['run', 'lazy'] },
    ]);
  });

  test('a factory wrapping one entry can also wrap a second entry locally', async () => {
    const built = await buildProject(
      {
        'first.cjs': "globalThis.__log.push('first'); module.exports = { n: 1 };",
        'second.cjs': "module.exports = require('./first.cjs');",
      },
      { first: './first.cjs', second: './second.cjs' },
      { input: { preserveEntrySignatures: false } },
    );
    expect(built.chunks).toHaveLength(2);
    expect(runEntries(built.dir, ['second.mjs', 'first.mjs'])).toMatchObject([
      { ok: true, value: { default: { n: 1 } }, log: ['first'] },
      { ok: true, value: { default: { n: 1 } }, log: ['first'] },
    ]);
  });

  test.each([false, true])(
    'a native node: import can precede the host unless redirected (%s)',
    async (redirect) => {
      const built = await buildProject(
        {
          'dep.cjs': 'module.exports = { value: 42 };',
          'main.js':
            "import path from 'node:path'; import dep from './dep.cjs'; export const value = [typeof path.join, dep.value];",
          'other.js': 'export const other = 0;',
        },
        { main: './main.js', other: './other.js' },
        {
          input: { external: ['node:path'] },
          output: { paths: redirect ? { 'node:path': 'path' } : undefined },
        },
      );
      expect(built.isStandaloneRuntime).toBe(redirect);
      expect(runEntries(built.dir, ['main.mjs'])).toEqual([
        { ok: true, keys: ['value'], value: ['function', 42], log: [] },
      ]);
    },
  );

  test.each(['native', 'redirected', 'modified'] as const)(
    'a runtime containing only the bare Node builtin import (%s)',
    async (kind) => {
      const built = await buildProject(
        {
          'main.js': "export const run = async () => (await import('./lazy.js')).value;",
          'lazy.js': 'export const value = 42;',
        },
        { main: './main.js' },
        {
          input: {
            platform: 'node',
            treeshake: false,
            plugins: kind === 'modified' ? [forceStandaloneRuntimePlugin] : [],
          },
          output: { paths: kind === 'redirected' ? { 'node:module': 'module' } : undefined },
        },
      );
      expect(built.isStandaloneRuntime).toBe(kind !== 'native');
      expect(built.chunks).toHaveLength(kind === 'native' ? 2 : 3);
      if (kind === 'native') {
        for (const chunk of built.chunks) expect(chunk.imports).toEqual(['node:module']);
      }
      expect(runEntries(built.dir, ['main.mjs'])).toEqual([
        { ok: true, keys: ['run'], value: 42, log: [] },
      ]);
    },
  );

  test.each(['allow-extension', 'strict', 'exports-only'] as const)(
    'a shared ESM entry respects %s when a user export collides with a helper',
    async (signature) => {
      const built = await buildProject(
        {
          'host.js':
            "import * as ns from './host-ns.js'; export const __exportAll = Object.keys(ns).join('');",
          'host-ns.js': 'export const a = 1;',
          'peer.js':
            "import { __exportAll } from './host.js'; import * as ns from './peer-ns.js'; export const run = () => __exportAll + Object.keys(ns).join('');",
          'peer-ns.js': 'export const b = 2;',
        },
        { host: './host.js', peer: './peer.js' },
        { input: { preserveEntrySignatures: signature }, output: { minifyInternalExports: false } },
      );
      const host = built.chunks.find((chunk) => chunk.fileName === 'host.mjs')!;
      if (signature === 'allow-extension') {
        expect(built.chunks).toHaveLength(2);
        expect(built.runtimeChunk).toBe(host);
        expect(host.exports).toEqual(['__exportAll', '__exportAll$1']);
      } else {
        expect(host.exports).toEqual(['__exportAll']);
      }
      expect(runEntries(built.dir, ['peer.mjs'])).toEqual([
        { ok: true, keys: ['run'], value: 'ab', log: [] },
      ]);
    },
  );

  test('a shared file containing only CJS wrappers can export helpers in CJS output', async () => {
    const built = await buildProject(
      {
        'shared.cjs':
          "globalThis.__log.push('shared'); let n = 0; module.exports = { inc: () => ++n };",
        'a.js': "import shared from './shared.cjs'; export const run = () => shared.inc();",
        'b.js': "import shared from './shared.cjs'; export const run = () => shared.inc();",
      },
      { a: './a.js', b: './b.js' },
      { output: { format: 'cjs' } },
    );
    expect(built.chunks).toHaveLength(3);
    expect(built.runtimeChunk?.name).toBe('shared');
    expect(runEntries(built.dir, ['b.cjs', 'a.cjs'])).toEqual([
      { ok: true, keys: ['run'], value: 1, log: ['shared'] },
      { ok: true, keys: ['run'], value: 2, log: ['shared'] },
    ]);
  });

  test.each([false, true])(
    'Rule 2: a bare import back to the sole consumer with an effectful peer (%s)',
    async (effect) => {
      const built = await buildProject(
        {
          'main.js':
            "import './vendor.js'; import './lib.js'; export const run = () => import('./lib.js');",
          'vendor.js': `import './setup.js'; ${effect ? "globalThis.__log.push('vendor');" : ''}`,
          'setup.js': "globalThis.__log.push('setup');",
          'lib.js': "globalThis.__log.push('lib');",
        },
        { main: './main.js' },
        {
          input: { preserveEntrySignatures: 'allow-extension' },
          output: {
            codeSplitting: {
              groups: [
                { name: 'vendor', test: /vendor\.js$/, includeDependenciesRecursively: false },
              ],
            },
          },
        },
      );
      const vendor = built.chunks.find((chunk) => chunk.name === 'vendor')!;
      expect(vendor.imports).toEqual(['main.mjs']);
      expect(built.chunks.find((chunk) => chunk.isEntry)?.imports).toContain(vendor.fileName);
      expect(built.isStandaloneRuntime).toBe(effect);
      expect(built.chunks).toHaveLength(effect ? 3 : 2);
      expect(runEntries(built.dir, ['main.mjs'])).toEqual([
        {
          ok: true,
          keys: ['run'],
          value: {},
          log: effect ? ['vendor', 'setup', 'lib'] : ['setup', 'lib'],
        },
      ]);
    },
  );

  test('Rule 2/4 negative control: keeps standalone for a consumer cycle with early helper access', async () => {
    // Force `a.js` and `b.js` into separate chunks so `a <-> b` forms a real static chunk cycle.
    // `a` is the sole runtime consumer (`__require`), and `b` calls `a`'s hoisted `getSep()`
    // before `a`'s body executes. If the runtime folded into `a`, `__require` would still be
    // uninitialized when `b` calls `getSep()`.
    const files = {
      'a.js': `
        import { sepFromB } from './b.js';
        export function getSep() { return require('node:path').sep; }
        export const run = () => [sepFromB, getSep()];
      `,
      'b.js': `
        import { getSep } from './a.js';
        export const sepFromB = getSep();
      `,
    };
    const options = {
      input: {
        platform: 'neutral' as const,
        external: ['node:path'],
        preserveEntrySignatures: 'allow-extension' as const,
      },
      output: {
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            { name: 'cycle-a', test: /a\.js$/ },
            { name: 'cycle-b', test: /b\.js$/ },
          ],
        },
      },
    };
    const built = await buildProject(files, { a: './a.js', b: './b.js' }, options);
    const cycleA = built.chunks.find((chunk) => chunk.moduleIds.some((id) => id.endsWith('/a.js')));
    const cycleB = built.chunks.find((chunk) => chunk.moduleIds.some((id) => id.endsWith('/b.js')));
    expect(cycleA).toBeDefined();
    expect(cycleB).toBeDefined();
    expect(cycleA?.imports).toContain(cycleB!.fileName);
    expect(cycleB?.imports).toContain(cycleA!.fileName);
    expect(built.isStandaloneRuntime).toBe(true);
    const runWithGlobalRequire = (dir: string, entry: string) =>
      JSON.parse(
        execFileSync(
          process.execPath,
          [
            '--input-type=module',
            '-e',
            `
              import { createRequire } from 'node:module';
              import { pathToFileURL } from 'node:url';
              globalThis.require = createRequire(import.meta.url);
              const mod = await import(pathToFileURL(process.argv[1]).href);
              console.log(JSON.stringify(mod.run()));
            `,
            path.join(dir, entry),
          ],
          { encoding: 'utf8', timeout: 10_000 },
        ),
      );
    expect(runWithGlobalRequire(built.dir, 'a.mjs')).toEqual([path.sep, path.sep]);
  });

  test.each([false, true])(
    'Rule 3: preserves shared exports when adding helpers, minifyInternalExports %s',
    async (minifyInternalExports) => {
      const built = await buildProject(
        {
          'shared-cjs.cjs': 'let n = 0;\nmodule.exports = { inc: () => ++n };\n',
          'shared.js':
            "import cjs from './shared-cjs.cjs';\nglobalThis.__log.push('shared');\nexport const __exportAll = cjs.inc;\n",
          'main-ns.js': 'export const m = 1;\n',
          'lazy-ns.js': 'export const l = 2;\n',
          'lazy.js':
            "import { __exportAll as inc } from './shared.js';\nimport * as ns from './lazy-ns.js';\nglobalThis.__log.push('lazy');\nexport const run = () => [inc(), Object.keys(ns)];\n",
          'main.js':
            "import { __exportAll as inc } from './shared.js';\nimport * as ns from './main-ns.js';\nglobalThis.__log.push('main');\nexport const run = async () => [inc(), Object.keys(ns), await (await import('./lazy.js')).run()];\n",
        },
        { main: './main.js' },
        { output: { minifyInternalExports } },
      );
      expect(built.isStandaloneRuntime).toBe(false);
      expect(built.runtimeChunk?.name).toBe('shared');
      expect(built.chunks).toHaveLength(3);
      // The new runtime export and the user's binding have the same source name.
      expect(built.runtimeChunk?.exports).toHaveLength(2);
      expect(new Set(built.runtimeChunk?.exports).size).toBe(2);
      // Stateful helper identity: `shared-cjs.cjs` runs once and increments 1 -> 2 across main and lazy.
      expect(runEntries(built.dir, ['main.mjs'])).toEqual([
        { ok: true, keys: ['run'], value: [1, ['m'], [2, ['l']]], log: ['shared', 'main', 'lazy'] },
      ]);
    },
  );

  test('Rule 3 negative control: stays standalone when a consumer imports [runtime, X, H] (chunk X first)', async () => {
    const built = await buildProject(
      {
        'first.js': "globalThis.__log.push('first');\nexport const f = 1;\n",
        'shared-cjs.cjs': 'module.exports = { s: 2 };\n',
        'shared.js':
          "import cjs from './shared-cjs.cjs';\nglobalThis.__log.push('shared');\nexport const s = cjs.s;\n",
        'main-ns.js': 'export const m = 3;\n',
        'lazy-ns.js': 'export const l = 4;\n',
        'lazy.js':
          "import { s } from './shared.js';\nimport * as ns from './lazy-ns.js';\nexport const run = () => [s, Object.keys(ns)];\n",
        'main.js':
          "import { f } from './first.js';\nimport { s } from './shared.js';\nimport * as ns from './main-ns.js';\nexport const run = async () => [f, s, Object.keys(ns), await (await import('./lazy.js')).run()];\n",
      },
      { main: './main.js', first: './first.js' },
    );
    expect(built.isStandaloneRuntime).toBe(true);
    expect(runEntries(built.dir, ['main.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: [1, 2, ['m'], [2, ['l']]], log: ['first', 'shared'] },
    ]);
  });

  test('Rule 3 negative control: stays standalone when an external import interleaves before H ([runtime, ext, H])', async () => {
    const extDir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-order-'));
    onTestFinished(() => rm(extDir, { recursive: true, force: true }));
    const extFile = path.join(extDir, 'ext.mjs');
    await writeFile(extFile, "globalThis.__log.push('ext');\nexport const e = 'ext';\n");
    const extUrl = pathToFileURL(extFile).href;

    const built = await buildProject(
      {
        'shared-cjs.cjs': 'module.exports = { s: 2 };\n',
        'shared.js':
          "import cjs from './shared-cjs.cjs';\nglobalThis.__log.push('shared');\nexport const s = cjs.s;\n",
        'main-ns.js': 'export const m = 3;\n',
        'lazy-ns.js': 'export const l = 4;\n',
        'lazy.js':
          "import { s } from './shared.js';\nimport * as ns from './lazy-ns.js';\nexport const run = () => [s, Object.keys(ns)];\n",
        'main.js': `import { e } from '${extUrl}';\nimport { s } from './shared.js';\nimport * as ns from './main-ns.js';\nexport const run = async () => [e, s, Object.keys(ns), await (await import('./lazy.js')).run()];\n`,
      },
      { main: './main.js' },
      { input: { external: [extUrl] } },
    );
    expect(built.isStandaloneRuntime).toBe(true);
    expect(runEntries(built.dir, ['main.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: ['ext', 2, ['m'], [2, ['l']]], log: ['ext', 'shared'] },
    ]);
  });

  test('Rule 3 negative controls: rejects manual group, TLA, dynamic target, and CJS with eager code', async () => {
    const baseFiles = {
      'shared-cjs.cjs': 'module.exports = { s: 2 };\n',
      'shared.js': "import cjs from './shared-cjs.cjs';\nexport const s = cjs.s;\n",
      'main-ns.js': 'export const m = 3;\n',
      'lazy-ns.js': 'export const l = 4;\n',
      'lazy.js':
        "import { s } from './shared.js';\nimport * as ns from './lazy-ns.js';\nexport const run = () => [s, Object.keys(ns)];\n",
      'main.js':
        "import { s } from './shared.js';\nimport * as ns from './main-ns.js';\nexport const run = async () => [s, Object.keys(ns), await (await import('./lazy.js')).run()];\n",
    };

    // 1. Manual code splitting group
    const manualGroup = await buildProject(
      baseFiles,
      { main: './main.js' },
      {
        output: { codeSplitting: { groups: [{ name: 'manual-shared', test: /shared/ }] } },
      },
    );
    expect(manualGroup.isStandaloneRuntime).toBe(true);

    // 2. Top-level await in H
    const withTla = await buildProject(
      {
        ...baseFiles,
        'shared.js':
          "await Promise.resolve();\nimport cjs from './shared-cjs.cjs';\nexport const s = cjs.s;\n",
      },
      { main: './main.js' },
    );
    expect(withTla.isStandaloneRuntime).toBe(true);

    // 3. Dynamic import target H
    const withDynamicTarget = await buildProject(
      {
        ...baseFiles,
        'main.js': `${baseFiles['main.js']}export const loadShared = () => import('./shared.js');\n`,
      },
      { main: './main.js' },
    );
    expect(withDynamicTarget.isStandaloneRuntime).toBe(true);

    // 4. CJS format
    const cjs = await buildProject(baseFiles, { main: './main.js' }, { output: { format: 'cjs' } });
    expect(cjs.isStandaloneRuntime).toBe(true);
  });

  test('Rule 4: keeps standalone for independent lazy consumers and preserves stateful helper identity', async () => {
    const built = await buildProject(
      {
        'shared-state.cjs': 'let count = 0;\nmodule.exports = { bump: () => ++count };\n',
        'lazy1.js':
          "import state from './shared-state.cjs';\nexport const run = () => state.bump();\n",
        'lazy2.js':
          "import state from './shared-state.cjs';\nexport const run = () => state.bump();\n",
        'main.js': `
          export const run = async () => {
            const a = await import('./lazy1.js');
            const b = await import('./lazy2.js');
            return [a.run(), b.run()];
          };
        `,
      },
      { main: './main.js' },
    );
    // Note: `shared-state.cjs` is a shared leaf common chunk consumed by both lazy1 and lazy2, so
    // Rule 3 folds into `shared-state` here — test independent consumers with NO shared chunk too:
    expect(runEntries(built.dir, ['main.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: [1, 2], log: [] },
    ]);

    const independent = await buildProject(
      {
        'c1.cjs': 'module.exports = { v: "one" };\n',
        'c2.cjs': 'module.exports = { v: "two" };\n',
        'lazy1.js': "import c1 from './c1.cjs';\nexport const v = c1.v;\n",
        'lazy2.js': "import c2 from './c2.cjs';\nexport const v = c2.v;\n",
        'main.js':
          "export const run = async () => [(await import('./lazy1.js')).v, (await import('./lazy2.js')).v];\n",
      },
      { main: './main.js' },
    );
    expect(independent.isStandaloneRuntime).toBe(true);
    expect(runEntries(independent.dir, ['main.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: ['one', 'two'], log: [] },
    ]);
  });

  test('Rule 2: a deferred import can keep the runtime in its sole lazy consumer', async () => {
    const deferBuilt = await buildProject(
      {
        'dep.js': "globalThis.__log.push('dep');\nexport const x = 10;\n",
        'lazy.js':
          "import defer * as d from './dep.js';\nglobalThis.__log.push('lazy');\nexport const read = () => d.x;\n",
        'main.js': `
          export const run = async () => {
            const l = await import('./lazy.js');
            globalThis.__log.push('before-read');
            return l.read();
          };
        `,
      },
      { main: './main.js' },
      { input: { experimental: { importDefer: true } } },
    );
    expect(deferBuilt.chunks).toHaveLength(2);
    expect(deferBuilt.runtimeChunk?.name).toBe('lazy');
    expect(runEntries(deferBuilt.dir, ['main.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: 10, log: ['lazy', 'before-read', 'dep'] },
    ]);
  });

  test('Rule 0: keeps the inlineChunks registry in a standalone runtime', async () => {
    const inlineBuilt = await buildProject(
      {
        'shared.js': "globalThis.__log.push('shared');\nexport const x = 99;\n",
        'a.js': "import { x } from './shared.js';\nexport const run = () => x + 1;\n",
        'b.js': "import { x } from './shared.js';\nexport const run = () => x + 2;\n",
      },
      { a: './a.js', b: './b.js' },
      {
        input: { preserveEntrySignatures: 'exports-only' },
        output: {
          strictExecutionOrder: true,
          codeSplitting: { inlineChunks: { maxSize: 10_000 } },
        },
      },
    );
    expect(inlineBuilt.isStandaloneRuntime).toBe(true);
    expect(runEntries(inlineBuilt.dir, ['a.mjs', 'b.mjs'])).toEqual([
      { ok: true, keys: ['run'], value: 100, log: ['shared'] },
      { ok: true, keys: ['run'], value: 101, log: ['shared'] },
    ]);
  });
});

describe('differential execution: optimized placement vs forced standalone', () => {
  interface Scenario {
    name: string;
    files: Record<string, string>;
    entries: Record<string, string>;
    runOrder: string[];
    esmOnly?: boolean;
  }

  const scenarios: Scenario[] = [
    {
      name: 'sole leaf consumer',
      files: {
        'dep.cjs': "globalThis.__log.push('dep');\nmodule.exports = { v: 11 };\n",
        'lazy.js':
          "import dep from './dep.cjs';\nglobalThis.__log.push('lazy');\nexport const v = dep.v;\n",
        'main.js':
          "globalThis.__log.push('main');\nexport const run = async () => (await import('./lazy.js')).v;\n",
      },
      entries: { main: './main.js' },
      runOrder: ['main'],
    },
    {
      name: 'shared leaf common chunk [runtime, H] with stateful helper',
      files: {
        'counter.cjs':
          "let n = 0;\nglobalThis.__log.push('counter');\nmodule.exports = { next: () => ++n };\n",
        'shared.js':
          "import counter from './counter.cjs';\nglobalThis.__log.push('shared');\nexport const next = counter.next;\n",
        'm-ns.js': 'export const a = 1;\n',
        'l-ns.js': 'export const b = 2;\n',
        'lazy.js':
          "import { next } from './shared.js';\nimport * as ns from './l-ns.js';\nglobalThis.__log.push('lazy');\nexport const run = () => [next(), Object.keys(ns)];\n",
        'main.js':
          "import { next } from './shared.js';\nimport * as ns from './m-ns.js';\nglobalThis.__log.push('main');\nexport const run = async () => [next(), Object.keys(ns), await (await import('./lazy.js')).run()];\n",
      },
      entries: { main: './main.js' },
      runOrder: ['main'],
    },
    {
      name: 'shared leaf with leading sibling [runtime, X, H]',
      files: {
        'first.js': "globalThis.__log.push('first');\nexport const f = 'F';\n",
        'shared.cjs': "globalThis.__log.push('shared-cjs');\nmodule.exports = { s: 'S' };\n",
        'shared.js':
          "import cjs from './shared.cjs';\nglobalThis.__log.push('shared');\nexport const s = cjs.s;\n",
        'ns1.js': 'export const k1 = 1;\n',
        'ns2.js': 'export const k2 = 2;\n',
        'lazy.js':
          "import { s } from './shared.js';\nimport * as ns from './ns2.js';\nexport const run = () => [s, Object.keys(ns)];\n",
        'main.js':
          "import { f } from './first.js';\nimport { s } from './shared.js';\nimport * as ns from './ns1.js';\nexport const run = async () => [f, s, Object.keys(ns), await (await import('./lazy.js')).run()];\n",
      },
      entries: { main: './main.js', first: './first.js' },
      runOrder: ['main'],
    },
    {
      name: 'entry throws after starting dynamic import',
      esmOnly: true,
      files: {
        'hn.js': 'export const q = 1;\n',
        'dn.js': 'export const z = 2;\n',
        'd.js':
          "import * as dn from './dn.js';\nglobalThis.__log.push('d:' + Object.keys(dn).join(','));\nexport const done = 'lazy-ok';\n",
        'main.js': `
          import * as hn from './hn.js';
          globalThis.__log.push('main:' + Object.keys(hn).join(','));
          globalThis.__lazyPromise = import('./d.js');
          throw new Error('entry-boom');
        `,
        'check.js': 'export const run = async () => (await globalThis.__lazyPromise).done;\n',
      },
      entries: { main: './main.js', check: './check.js' },
      runOrder: ['main', 'check'],
    },
  ];

  const configs: {
    label: string;
    format: 'esm' | 'cjs';
    minify: boolean;
    strictExecutionOrder: boolean;
    onDemandWrapping?: boolean;
  }[] = [
    { label: 'esm', format: 'esm', minify: false, strictExecutionOrder: false },
    { label: 'esm+minify', format: 'esm', minify: true, strictExecutionOrder: false },
    { label: 'esm+strict', format: 'esm', minify: false, strictExecutionOrder: true },
    {
      label: 'esm+strict+onDemand+minify',
      format: 'esm',
      minify: true,
      strictExecutionOrder: true,
      onDemandWrapping: true,
    },
    { label: 'cjs', format: 'cjs', minify: false, strictExecutionOrder: false },
    { label: 'cjs+strict+minify', format: 'cjs', minify: true, strictExecutionOrder: true },
  ];

  for (const scenario of scenarios) {
    const applicableConfigs = scenario.esmOnly
      ? configs.filter((cfg) => cfg.format === 'esm')
      : configs;

    test.each(applicableConfigs)(
      `${scenario.name} ($label)`,
      async ({ format, minify, strictExecutionOrder, onDemandWrapping }) => {
        const ext = format === 'cjs' ? 'cjs' : 'mjs';
        const inputOpts: Omit<InputOptions, 'cwd' | 'input'> = onDemandWrapping
          ? { experimental: { onDemandWrapping: true } }
          : {};
        const outputOpts: OutputOptions = { format, minify, strictExecutionOrder };

        const optimized = await buildProject(scenario.files, scenario.entries, {
          input: inputOpts,
          output: outputOpts,
        });
        const standalone = await buildProject(scenario.files, scenario.entries, {
          input: { ...inputOpts, plugins: [forceStandaloneRuntimePlugin] },
          output: outputOpts,
        });

        expect(standalone.isStandaloneRuntime).toBe(true);
        const filesToRun = scenario.runOrder.map((name) => `${name}.${ext}`);
        expect(runEntries(optimized.dir, filesToRun)).toEqual(
          runEntries(standalone.dir, filesToRun),
        );
      },
      20_000,
    );
  }
});
