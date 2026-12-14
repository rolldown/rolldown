import { rolldown, VERSION } from 'rolldown';
import { viteModulePreloadPolyfillPlugin } from 'rolldown/experimental';
import { replacePlugin } from 'rolldown/plugins';

import { existsSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { expect, test } from 'vitest';

// The `.rolldown` dir is generated under `InputOptions.cwd`, which `runBundle` sets to this directory.
const dotRolldownFileName = join(import.meta.dirname, 'node_modules/.rolldown');
const requestedSessionId = 'requested-devtools-session';
const polyfillId = '\0vite/modulepreload-polyfill.js';

function normalizePath(path) {
  return path.replaceAll('\\', '/');
}

function expectPathToEndWith(path, suffix) {
  expect(normalizePath(path).endsWith(suffix)).toBe(true);
}

test(`emit data for devtool`, async () => {
  // Clean up previous test data if exists
  if (existsSync(dotRolldownFileName)) {
    rmSync(dotRolldownFileName, { recursive: true, force: true });
  }

  const polyfill = viteModulePreloadPolyfillPlugin();
  expect(polyfill.meta).toMatchObject({
    packageName: 'rolldown',
    version: VERSION,
    description: expect.stringMatching(/preload/i),
  });
  polyfill.meta = { packageName: 'app-polyfill', description: 'Preloads the app shell.' };
  const renderedModuleSizes = await runBundle();

  const dotRolldownDir = readdirSync(dotRolldownFileName);
  expect(dotRolldownDir).toEqual([requestedSessionId]);
  const debugDataDir = readdirSync(join(dotRolldownFileName, requestedSessionId));
  // Expect `logs.json` and `meta.json` exist
  expect(debugDataDir).toContain('logs.json');
  expect(debugDataDir).toContain('meta.json');

  // Ensure there are no invalid uninjected variables in the logs
  const variables = ['${build_id}', '${session_id}', '${hook_resolve_id_trigger}'];
  const logsContent = readFileSync(join(dotRolldownFileName, requestedSessionId, 'logs.json'));
  for (const variable of variables) {
    expect(logsContent.includes(variable)).toBe(false);
  }

  const logs = logsContent
    .toString()
    .trim()
    .split('\n')
    .map((line) => JSON.parse(line));
  for (const event of logs) {
    if (event.action !== 'StringRef') {
      expect(event.session_id).toBe(requestedSessionId);
    }
  }

  const moduleGraphReady = logs.find((event) => event.action === 'ModuleGraphReady');
  expect(moduleGraphReady).toBeDefined();
  expect(moduleGraphReady.modules.find((module) => module.id === polyfillId)?.description).toMatch(
    /modulepreload/i,
  );
  expect(
    moduleGraphReady.modules.find((module) => module.id === '\0rolldown/runtime.js')?.description,
  ).toMatch(/runtime/i);
  const entryModule = moduleGraphReady.modules.find((module) => /[\\/]index\.ts$/.test(module.id));
  expect(entryModule).toBeDefined();
  expect(entryModule.imports).toContainEqual(
    expect.objectContaining({
      kind: 'dynamic-import',
      module_request: './async',
    }),
  );

  const chunkGraphReady = logs.find((event) => event.action === 'ChunkGraphReady');
  expect(chunkGraphReady).toBeDefined();
  expect(
    chunkGraphReady.chunks.some((chunk) =>
      chunk.imports.some((item) => item.kind === 'dynamic-import'),
    ),
  ).toBe(true);
  const chunkById = new Map(chunkGraphReady.chunks.map((chunk) => [chunk.chunk_id, chunk]));

  const renderChunkStarts = logs.filter((event) => event.action === 'HookRenderChunkStart');
  const renderChunkEnds = new Map(
    logs
      .filter((event) => event.action === 'HookRenderChunkEnd')
      .map((event) => [event.call_id, event]),
  );
  for (const start of renderChunkStarts) {
    expect(chunkById.has(start.chunk_id)).toBe(true);
    expect(renderChunkEnds.get(start.call_id)?.chunk_id).toBe(start.chunk_id);
  }
  const assetsReady = logs.find((event) => event.action === 'AssetsReady');
  const renderedChunkIds = assetsReady.assets
    .map((asset) => asset.chunk_id)
    .filter((chunkId) => chunkId !== null);
  expect(renderedChunkIds.length).toBeGreaterThan(1);
  expect(
    renderChunkStarts
      .filter((event) => event.plugin_name === 'test')
      .map((event) => event.chunk_id)
      .sort((a, b) => a - b),
  ).toEqual(renderedChunkIds.sort((a, b) => a - b));

  const packageGraphReady = logs.find((event) => event.action === 'PackageGraphReady');
  expect(packageGraphReady).toBeDefined();

  function expectPackageSize(pkg) {
    expect(Number.isInteger(pkg.size)).toBe(true);
    expect(pkg.size).toBeGreaterThanOrEqual(0);

    let expectedSize = 0;
    for (const moduleId of pkg.modules) {
      const moduleSize = renderedModuleSizes.get(moduleId);
      expect(moduleSize).toBeDefined();
      expectedSize += moduleSize;
    }
    expect(pkg.size).toBe(expectedSize);
  }

  function expectPackageChunkLinks(pkg) {
    expect(['direct', 'transitive']).toContain(pkg.dependency_type);
    expect(pkg.modules).toEqual([...new Set(pkg.modules)]);
    expect(pkg.chunk_ids).toEqual([...new Set(pkg.chunk_ids)]);

    if (pkg.is_used) {
      expect(pkg.modules.length).toBeGreaterThan(0);
      expect(pkg.chunk_ids.length).toBeGreaterThan(0);
    }

    for (const chunkId of pkg.chunk_ids) {
      const chunk = chunkById.get(chunkId);
      expect(chunk).toBeDefined();
      expect(pkg.modules.some((moduleId) => chunk.modules.includes(moduleId))).toBe(true);
    }
  }

  for (const pkg of packageGraphReady.packages) {
    expectPackageChunkLinks(pkg);
    expectPackageSize(pkg);
  }

  const metaInfoPackage = packageGraphReady.packages.find((pkg) => pkg.name === 'meta-info-lib');
  expect(metaInfoPackage).toEqual(
    expect.objectContaining({
      dependency_type: 'direct',
      is_used: true,
      version: '1.2.3',
    }),
  );
  expect(metaInfoPackage.package_id).toBe(metaInfoPackage.package_root);
  expectPathToEndWith(metaInfoPackage.package_root, 'node_modules/meta-info-lib');
  expectPathToEndWith(metaInfoPackage.package_json_path, 'node_modules/meta-info-lib/package.json');
  expect(metaInfoPackage.size).toBeGreaterThan(0);
  expect(metaInfoPackage.modules).toHaveLength(1);
  expectPathToEndWith(metaInfoPackage.modules[0], 'node_modules/meta-info-lib/index.js');

  const duplicatePackages = packageGraphReady.packages.filter(
    (pkg) => pkg.name === 'duplicate-lib',
  );
  expect(duplicatePackages).toHaveLength(2);
  expect(duplicatePackages.map((pkg) => pkg.version)).toEqual(['1.0.0', '2.0.0']);
  expect(duplicatePackages.every((pkg) => pkg.dependency_type === 'direct')).toBe(true);
  expect(duplicatePackages.every((pkg) => pkg.is_used)).toBe(true);
  expect(duplicatePackages.every((pkg) => pkg.size > 0)).toBe(true);
  expect(new Set(duplicatePackages.map((pkg) => pkg.package_root)).size).toBe(2);
  expectPathToEndWith(duplicatePackages[0].package_root, 'node_modules/duplicate-a');
  expectPathToEndWith(duplicatePackages[1].package_root, 'node_modules/duplicate-b');
  expect(duplicatePackages[0].modules).toHaveLength(1);
  expectPathToEndWith(duplicatePackages[0].modules[0], 'node_modules/duplicate-a/index.js');
  expect(duplicatePackages[1].modules).toHaveLength(1);
  expectPathToEndWith(duplicatePackages[1].modules[0], 'node_modules/duplicate-b/index.js');

  const duplicatePackageIndices = packageGraphReady.packages.flatMap((pkg, index) =>
    pkg.name === 'duplicate-lib' ? [index] : [],
  );
  expect(duplicatePackageIndices[1]).toBe(duplicatePackageIndices[0] + 1);

  const directGraphPackage = packageGraphReady.packages.find(
    (pkg) => pkg.name === 'direct-graph-lib',
  );
  expect(directGraphPackage).toEqual(
    expect.objectContaining({
      dependency_type: 'direct',
      is_used: true,
      version: '1.0.0',
    }),
  );
  expectPathToEndWith(directGraphPackage.package_root, 'node_modules/direct-graph-lib');
  expect(directGraphPackage.size).toBeGreaterThan(0);
  expect(directGraphPackage.modules).toHaveLength(1);
  expectPathToEndWith(directGraphPackage.modules[0], 'node_modules/direct-graph-lib/index.js');

  const transitiveGraphPackage = packageGraphReady.packages.find(
    (pkg) => pkg.name === 'transitive-graph-lib',
  );
  expect(transitiveGraphPackage).toEqual(
    expect.objectContaining({
      dependency_type: 'transitive',
      is_used: true,
      version: '1.0.0',
    }),
  );
  expectPathToEndWith(transitiveGraphPackage.package_root, 'node_modules/transitive-graph-lib');
  expect(transitiveGraphPackage.size).toBeGreaterThan(0);
  expect(transitiveGraphPackage.modules).toHaveLength(1);
  expectPathToEndWith(
    transitiveGraphPackage.modules[0],
    'node_modules/transitive-graph-lib/index.js',
  );

  const unusedPackage = packageGraphReady.packages.find((pkg) => pkg.name === 'unused-lib');
  expect(unusedPackage).toEqual(
    expect.objectContaining({
      dependency_type: 'direct',
      is_used: false,
      version: '1.0.0',
    }),
  );
  expectPathToEndWith(unusedPackage.package_root, 'node_modules/unused-lib');
  expectPathToEndWith(unusedPackage.package_json_path, 'node_modules/unused-lib/package.json');
  expect(unusedPackage.size).toBe(0);
  expect(unusedPackage.modules).toEqual([]);
  expect(unusedPackage.chunk_ids).toEqual([]);

  const metaContent = readFileSync(join(dotRolldownFileName, requestedSessionId, 'meta.json'));
  for (const variable of variables) {
    expect(metaContent.includes(variable)).toBe(false);
  }
  const metaEvents = metaContent
    .toString()
    .trim()
    .split('\n')
    .map((line) => JSON.parse(line));
  expect(metaEvents.length).toBeGreaterThan(0);
  expect(metaEvents.every((event) => event.session_id === requestedSessionId)).toBe(true);
  const sessionMeta = metaEvents.find((event) => event.action === 'SessionMeta');
  const pluginsByName = new Map(sessionMeta.plugins.map((plugin) => [plugin.name, plugin]));
  expect(pluginsByName.get(polyfill.name)).toMatchObject({
    package_name: polyfill.meta.packageName,
    description: polyfill.meta.description,
  });
  expect(pluginsByName.get(polyfill.name)).not.toHaveProperty('version');
  expect(pluginsByName.get('builtin:data-url')).toMatchObject({
    package_name: 'rolldown',
    version: VERSION,
    description: expect.stringMatching(/data URL/i),
  });
  expect(pluginsByName.get('builtin:source-phase-wasm')).toMatchObject({
    package_name: 'rolldown',
    version: VERSION,
    description: expect.stringMatching(/WebAssembly/),
  });
  expect(pluginsByName.get('test')).toMatchObject({
    package_name: 'example-plugin',
    version: '1.0.0',
  });

  // `is_js` comes from the plugin's implementation, not its name.
  expect(pluginsByName.get('test')?.is_js).toBe(true);
  expect(pluginsByName.get('rolldown:js-named-like-builtin')?.is_js).toBe(true);
  expect(pluginsByName.get('builtin:replace')?.is_js).toBe(false);

  async function runBundle() {
    const bundle = await rolldown({
      devtools: {
        sessionId: requestedSessionId,
      },
      cwd: import.meta.dirname,
      input: [join(import.meta.dirname, 'index.ts'), 'vite/modulepreload-polyfill'],
      resolve: {
        // This needs to be explicitly set for now because oxc resolver doesn't
        // assume default exports conditions. Rolldown will ship with a default that
        // aligns with Vite in the future.
        conditionNames: ['import'],
      },
      plugins: [
        polyfill,
        replacePlugin({ __DEVTOOLS_TEST_UNUSED__: '0' }),
        {
          name: 'rolldown:js-named-like-builtin',
        },
        {
          name: 'test',
          meta: { packageName: 'example-plugin', version: '1.0.0' },
          buildEnd() {
            const info = this.getModuleInfo(polyfillId);
            const original = info.description;
            expect(original).toMatch(/modulepreload/i);
            info.description = 'Local description';
            expect(info.description).toBe('Local description');
            info.description = undefined;
            expect(info.description).toBeUndefined();
            expect(this.getModuleInfo(polyfillId).description).toBe(original);
          },
          renderChunk(code) {
            return code + '\n// test';
          },
        },
        {
          name: 'test-resolve',
          async resolveId(source, importer) {
            // Test this.resolve functionality
            if (source === './hello' && importer) {
              console.log(`[test-resolve] Resolving "${source}" from "${importer}"`);

              // Use this.resolve to resolve the module
              const resolved = await this.resolve('./hello.ts', importer, {
                skipSelf: true, // Skip this plugin to avoid infinite recursion
              });

              if (resolved) {
                console.log(`[test-resolve] Successfully resolved to: ${resolved.id}`);
                return resolved;
              } else {
                console.log(`[test-resolve] Failed to resolve "${source}"`);
              }
            }
            return null;
          },
        },
      ],
    });
    const { output } = await bundle.generate();
    const renderedModuleSizes = new Map();
    for (const item of output) {
      if (item.type !== 'chunk') {
        continue;
      }

      for (const [moduleId, module] of Object.entries(item.modules)) {
        renderedModuleSizes.set(
          moduleId,
          (renderedModuleSizes.get(moduleId) ?? 0) + Buffer.byteLength(module.code ?? ''),
        );
      }
    }
    // Devtools log files are only guaranteed complete after `close()` — the
    // writer thread drains and flushes on the CloseSession ack.
    await bundle.close();
    return renderedModuleSizes;
  }
});

test.each([
  { isServer: true, format: 'esm' },
  { isServer: false, format: 'cjs' },
])(
  'omits the description of an empty polyfill ($isServer, $format)',
  async ({ isServer, format }) => {
    const bundle = await rolldown({
      input: 'vite/modulepreload-polyfill',
      plugins: [
        viteModulePreloadPolyfillPlugin({ isServer }),
        {
          name: 'check-empty-polyfill',
          buildEnd() {
            const info = this.getModuleInfo(polyfillId);
            expect(info.code).toBe('');
            expect(info.description).toBeUndefined();
          },
        },
      ],
    });
    await bundle.generate({ format });
    await bundle.close();
  },
);
