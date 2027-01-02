import { execa } from 'execa';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import nodePath from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { rolldown, type Plugin } from 'rolldown';
import { viteResolvePlugin } from 'rolldown/experimental';
import { stringifyModuleId } from 'rolldown/utils';
import { expect, test, vi } from 'vitest';

// `@rolldown/test-dual-format` maps `import` to `index.mjs` and `require` to
// `index.cjs` in its `exports` field.
const DUAL_FORMAT_PACKAGE = '@rolldown/test-dual-format';

const importer = nodePath.join(import.meta.dirname, 'main.js');

// `fixtures/tsconfig-paths/tsconfig.json` maps `@/*` onto `./src/*`.
const TSCONFIG_PATHS_FIXTURE = nodePath.join(import.meta.dirname, 'fixtures/tsconfig-paths');
const tsconfigPathsImporter = nodePath.join(TSCONFIG_PATHS_FIXTURE, 'src/main.ts');

type CallableResolveIdHook = (
  id: string,
  importer?: string | null,
  options?: {
    isEntry?: boolean;
    kind?: string;
    scan?: boolean;
    custom?: Record<string, unknown>;
    attributes?: Record<string, string>;
    importerRawId?: string;
  },
) => Promise<
  | {
      id: string;
      external?: boolean | 'absolute' | 'relative';
      moduleSideEffects?: boolean | 'no-treeshake';
      packageJsonPath?: string;
    }
  | null
  | undefined
>;

function createViteResolvePlugin({
  isBuild = false,
  isBundled,
  environmentConsumer = 'server',
  builtins = [],
  convertExternalRequire = false,
  external = true,
  noExternal = true,
  root = import.meta.dirname,
  tsconfigPaths = false,
  finalizeBareSpecifier,
  finalizeOtherSpecifiers,
  onWarn,
}: {
  isBuild?: boolean;
  isBundled?: boolean;
  environmentConsumer?: 'client' | 'server';
  builtins?: Array<string | RegExp>;
  convertExternalRequire?: boolean;
  external?: true | string[];
  noExternal?: true | string[];
  root?: string;
  tsconfigPaths?: boolean;
  finalizeBareSpecifier?: Parameters<typeof viteResolvePlugin>[0]['finalizeBareSpecifier'];
  finalizeOtherSpecifiers?: Parameters<typeof viteResolvePlugin>[0]['finalizeOtherSpecifiers'];
  onWarn?: (message: string) => void;
} = {}) {
  return viteResolvePlugin({
    resolveOptions: {
      isBuild,
      isBundled,
      isProduction: false,
      asSrc: false,
      preferRelative: false,
      root,
      scan: false,
      mainFields: ['main'],
      conditions: ['node'],
      externalConditions: ['node'],
      extensions: ['.js'],
      tryIndex: true,
      preserveSymlinks: false,
      tsconfigPaths,
    },
    environmentConsumer,
    environmentName: environmentConsumer === 'client' ? 'client' : 'ssr',
    convertExternalRequire,
    builtins,
    external,
    noExternal,
    dedupe: [],
    legacyInconsistentCjsInterop: false,
    resolveSubpathImports: () => undefined,
    finalizeBareSpecifier,
    finalizeOtherSpecifiers,
    onWarn,
  });
}

function createResolveIdHook(
  options: Parameters<typeof createViteResolvePlugin>[0] = {},
): CallableResolveIdHook {
  const plugin = createViteResolvePlugin(options);
  // `viteResolvePlugin` returns a callable builtin plugin, but its declared
  // type does not carry the hook methods.
  return (plugin as unknown as { resolveId: CallableResolveIdHook }).resolveId;
}

async function bundleNodeBuiltinRequire({
  platform,
  builtins = [],
  specifier = 'node:util',
  root,
}: {
  platform: 'browser' | 'node';
  builtins?: Array<string | RegExp>;
  specifier?: string;
  root?: string;
}) {
  const warnings: string[] = [];
  const entryPlugin: Plugin = {
    name: 'entry',
    resolveId(id) {
      if (id === 'entry') return id;
    },
    load(id) {
      if (id === 'entry') return `module.exports = require(${JSON.stringify(specifier)})`;
    },
  };
  const bundle = await rolldown({
    input: 'entry',
    platform,
    plugins: [
      entryPlugin,
      createViteResolvePlugin({
        isBuild: true,
        builtins,
        convertExternalRequire: platform === 'browser',
        external: [],
        root,
        onWarn(message) {
          warnings.push(message);
        },
      }),
    ],
  });
  const { output } = await bundle.generate({ format: 'esm' });
  const chunk = output.find((item) => item.type === 'chunk');
  return { code: chunk!.code, warnings };
}

async function bundleNodeBuiltinNamedImport(options: { isBuild: boolean; isBundled?: boolean }) {
  const entryPlugin: Plugin = {
    name: 'entry',
    resolveId(id) {
      if (id === 'entry') return id;
    },
    load(id) {
      if (id === 'entry') {
        return `import { readFileSync } from 'node:fs'; export const read = () => readFileSync;`;
      }
    },
  };
  const bundle = await rolldown({
    input: 'entry',
    platform: 'browser',
    plugins: [
      entryPlugin,
      createViteResolvePlugin({ ...options, environmentConsumer: 'client', noExternal: [] }),
    ],
  });
  const { output } = await bundle.generate({ format: 'esm' });
  const { read }: { read: () => unknown } = await import(
    `data:text/javascript,${encodeURIComponent(output[0].code)}`
  );
  return read;
}

test('resolveId forwards `options.kind` to the native resolver', async () => {
  const resolveId = createResolveIdHook();

  const requireCall = await resolveId(DUAL_FORMAT_PACKAGE, importer, {
    kind: 'require-call',
  });
  expect(requireCall?.id).toMatch(/index\.cjs$/);

  const importStatement = await resolveId(DUAL_FORMAT_PACKAGE, importer, {
    kind: 'import-statement',
  });
  expect(importStatement?.id).toMatch(/index\.mjs$/);
});

test('resolveId finalizes attributed bare imports as source URLs', async () => {
  const root = nodePath.join(import.meta.dirname, 'fixtures/vite-resolve-attributes');
  const rawImporter = nodePath.join(root, 'main.js');
  const importerId = stringifyModuleId(rawImporter, { kind: 'importer' });
  const finalizeBareSpecifier = vi.fn(() => '/optimized.js');
  const finalizeOtherSpecifiers = vi.fn((id: string) => id + '?v=source');
  const resolveId = createResolveIdHook({
    root,
    finalizeBareSpecifier,
    finalizeOtherSpecifiers,
  });

  const plain = await resolveId('fixture-dep', importerId);
  expect(plain?.id).toBe('/optimized.js');
  expect(finalizeBareSpecifier).toHaveBeenCalledExactlyOnceWith(
    expect.stringMatching(/fixture-dep[\\/]index\.js$/),
    'fixture-dep',
    rawImporter,
  );

  const attributed = await resolveId('fixture-dep', importerId, {
    attributes: { kind: 'fixture' },
  });
  expect(attributed?.id).toMatch(/fixture-dep[\\/]index\.js\?v=source$/);
  expect(finalizeBareSpecifier).toHaveBeenCalledTimes(1);
  expect(finalizeOtherSpecifiers).toHaveBeenCalledExactlyOnceWith(
    expect.stringMatching(/fixture-dep[\\/]index\.js$/),
    'fixture-dep',
  );

  const direct = await resolveId(
    './node_modules/fixture-dep/index.js',
    nodePath.join(root, 'virtual', 'main.js'),
    { importerRawId: rawImporter },
  );
  expect(direct?.id).toBe(attributed?.id);
});

test('resolveId defaults to the `import` kind when `options.kind` is absent', async () => {
  const resolveId = createResolveIdHook();

  const resolved = await resolveId(DUAL_FORMAT_PACKAGE, importer, {});
  expect(resolved?.id).toMatch(/index\.mjs$/);
});

test('resolveId rejects an invalid `options.kind`', async () => {
  const resolveId = createResolveIdHook();

  await expect(resolveId(DUAL_FORMAT_PACKAGE, importer, { kind: 'not-a-kind' })).rejects.toThrow(
    'Invalid import kind',
  );
});

test('resolveId reports the `packageJsonPath` the native resolver found', async () => {
  const resolveId = createResolveIdHook();

  const resolved = await resolveId(DUAL_FORMAT_PACKAGE, importer, {});
  // Without it the caller has to re-infer the module format from the id alone.
  expect(resolved?.packageJsonPath).toMatch(/test-dual-format[\\/]package\.json$/);
});

test('resolveId only takes the glob path for `custom["vite:import-glob"]`', async () => {
  const resolveId = createResolveIdHook({
    root: TSCONFIG_PATHS_FIXTURE,
    tsconfigPaths: true,
  });

  // A glob pattern cannot be resolved to a file on disk, so an `import.meta.glob`
  // resolution takes the tsconfig `paths` mapping as-is.
  const glob = await resolveId('@/dir/a', tsconfigPathsImporter, {
    custom: { 'vite:import-glob': {} },
  });
  expect(glob?.id).toMatch(/[\\/]src[\\/]dir[\\/]a$/);

  // Everything else goes through the resolver, which appends the extension.
  const plain = await resolveId('@/dir/a', tsconfigPathsImporter, {});
  expect(plain?.id).toMatch(/[\\/]src[\\/]dir[\\/]a\.js$/);

  // `custom` metadata belonging to another plugin must not switch a normal
  // resolution onto the glob path.
  const unrelatedCustom = await resolveId('@/dir/a', tsconfigPathsImporter, {
    custom: { 'some-other-plugin': { key: 'value' } },
  });
  expect(unrelatedCustom?.id).toBe(plain?.id);
});

test('resolveId handles Node builtins when called directly in build mode', async () => {
  const resolveId = createResolveIdHook({
    isBuild: true,
    builtins: ['node:util'],
    convertExternalRequire: true,
  });

  await expect(
    resolveId('node:util', importer, { kind: 'import-statement' }),
  ).resolves.toMatchObject({
    id: 'node:util',
    external: true,
    moduleSideEffects: false,
  });
});

test('build does not externalize a dependency whose importer resolves a different copy', async () => {
  const root = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-vite-resolve-'));
  try {
    const writePackage = async (dir: string, version: string) => {
      await mkdir(dir, { recursive: true });
      await Promise.all([
        writeFile(nodePath.join(dir, 'index.js'), `module.exports = ${JSON.stringify(version)};`),
        writeFile(
          nodePath.join(dir, 'package.json'),
          JSON.stringify({ name: 'dep', version, main: 'index.js' }),
        ),
      ]);
    };
    const hoisted = nodePath.join(root, 'node_modules/dep');
    const nested = nodePath.join(root, 'node_modules/lib/node_modules/dep');
    await writePackage(hoisted, '5.0.0');
    await writePackage(nested, '6.0.0');
    await writeFile(nodePath.join(root, 'node_modules/lib/index.js'), '');
    const resolveId = createResolveIdHook({ isBuild: true, root, external: [], noExternal: [] });

    // `lib` has its own copy, so the output could not load the right one from the root.
    const fromLib = await resolveId('dep', nodePath.join(root, 'node_modules/lib/index.js'), {
      kind: 'import-statement',
    });
    expect(fromLib?.external).toBeFalsy();
    expect(fromLib?.id).toBe(nodePath.join(nested, 'index.js').split(nodePath.sep).join('/'));

    // An importer that resolves the same copy as the root still externalizes it.
    const fromRoot = await resolveId('dep', nodePath.join(root, 'main.js'), {
      kind: 'import-statement',
    });
    expect(fromRoot?.external).toBeTruthy();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('build keeps a dependency external when it is listed in `external`, even with a nested copy', async () => {
  const root = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-vite-resolve-'));
  try {
    const writePackage = async (dir: string, version: string) => {
      await mkdir(dir, { recursive: true });
      await Promise.all([
        writeFile(nodePath.join(dir, 'index.js'), `module.exports = ${JSON.stringify(version)};`),
        writeFile(
          nodePath.join(dir, 'package.json'),
          JSON.stringify({ name: 'dep', version, main: 'index.js' }),
        ),
      ]);
    };
    await writePackage(nodePath.join(root, 'node_modules/dep'), '5.0.0');
    await writePackage(nodePath.join(root, 'node_modules/lib/node_modules/dep'), '6.0.0');
    await writeFile(nodePath.join(root, 'node_modules/lib/index.js'), '');
    const resolveId = createResolveIdHook({
      isBuild: true,
      root,
      external: ['dep'],
      noExternal: [],
    });

    // The user asked for `dep` to be external, so the importer's nested copy does not change that.
    const fromLib = await resolveId('dep', nodePath.join(root, 'node_modules/lib/index.js'), {
      kind: 'import-statement',
    });
    expect(fromLib?.external).toBeTruthy();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('an `update` watch event clears a cached miss', async () => {
  const root = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-vite-resolve-'));
  try {
    const plugin = createViteResolvePlugin({ root }) as unknown as {
      resolveId: CallableResolveIdHook;
      watchChange: (id: string, change: { event: string }) => Promise<void>;
    };
    const main = nodePath.join(root, 'main.js');
    await writeFile(main, `import { a } from './a'`);

    expect(await plugin.resolveId('./a', main, {})).toBeFalsy();

    // A file deleted and written again within a short time (e.g. by
    // `git checkout`) is reported as a single `update` by chokidar's
    // `atomic` option.
    const file = nodePath.join(root, 'a.js');
    await writeFile(file, 'export const a = 1');
    await plugin.watchChange(file, { event: 'update' });

    expect((await plugin.resolveId('./a', main, {}))?.id).toMatch(/[\\/]a\.js$/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('converts automatically externalized Node builtin require calls for ssr.target=webworker builds', async () => {
  const { code, warnings } = await bundleNodeBuiltinRequire({ platform: 'browser' });

  expect(code).toContain('from "node:util"');
  expect(code).not.toContain('__require("node:util")');
  expect(warnings).toStrictEqual([
    expect.stringContaining('Automatically externalized node built-in module "node:util"'),
  ]);
});

test('converts configured Node builtin require calls for ssr.target=webworker builds', async () => {
  const { code, warnings } = await bundleNodeBuiltinRequire({
    platform: 'browser',
    builtins: ['node:util'],
  });

  expect(code).toContain('from "node:util"');
  expect(code).not.toContain('__require("node:util")');
  expect(warnings).toStrictEqual([]);
});

test('converts external Node builtin require calls when an npm package with the same name is installed', async () => {
  const root = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-vite-resolve-'));
  try {
    const packageRoot = nodePath.join(root, 'node_modules/util');
    await mkdir(packageRoot, { recursive: true });
    await Promise.all([
      writeFile(nodePath.join(packageRoot, 'index.js'), 'module.exports = {};'),
      writeFile(
        nodePath.join(packageRoot, 'package.json'),
        JSON.stringify({ name: 'util', version: '0.12.5', main: 'index.js' }),
      ),
    ]);

    const { code, warnings } = await bundleNodeBuiltinRequire({
      platform: 'browser',
      builtins: ['util'],
      specifier: 'util',
      root,
    });

    expect(code).toContain('from "util"');
    expect(code).not.toContain('__require("util")');
    expect(warnings).toStrictEqual([]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('keeps Node builtin require calls for node builds', async () => {
  const { code } = await bundleNodeBuiltinRequire({
    platform: 'node',
    builtins: ['node:util'],
  });
  expect(code).toContain('__require("node:util")');
});

test('a bundled dev environment allows named imports from the Node builtin stub', async () => {
  const read = await bundleNodeBuiltinNamedImport({ isBuild: false, isBundled: true });
  expect(read).toThrow('Cannot access "node:fs.readFileSync" in client code');
});

test('`isBundled` defaults to `isBuild`', async () => {
  const read = await bundleNodeBuiltinNamedImport({ isBuild: true });
  expect(read).toThrow('Cannot access "node:fs.readFileSync" in client code');

  await expect(bundleNodeBuiltinNamedImport({ isBuild: false })).rejects.toThrow('MISSING_EXPORT');
});

test('callable builtin callbacks follow the JavaScript owner lifetime', async () => {
  await execa(
    process.execPath,
    ['--expose-gc', fileURLToPath(new URL('./callable-builtin-gc.mjs', import.meta.url))],
    { timeout: 15000 },
  );
});
