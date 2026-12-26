import fs from 'node:fs';
import nodePath from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { dts } from 'rolldown-plugin-dts';
import * as ts from 'typescript';

import { CopyAddonPlugin } from './copy-addon-plugin';
import type { BuildOptions, Plugin } from './src/index';
import { build } from './src/index';
import { styleText } from './src/utils/style-text';

const __dirname = nodePath.join(fileURLToPath(import.meta.url), '..');

const buildMeta = (function makeBuildMeta() {
  // Refer to `@rolldown/browser` package.
  // In `@rolldown/browser`, there will be two builds:
  // - ESM for Node (used in StackBlitz / WebContainers)
  // - ESM for browser bundlers (used in Vite and running in the browser)
  type TargetBrowserPkg = 'browser-pkg';

  // Refer to `rolldown` package
  type TargetRolldownPkg = 'rolldown-pkg';

  type TargetRolldownPkgWasi = 'rolldown-pkg-wasi';

  // Refer to `@rolldown/workerd` package: the entries of `rolldown` on the
  // single-thread Emscripten binding, for workerd, web pages and Node.js (used in StackBlitz).
  type TargetWorkerdPkg = 'workerd-pkg';

  const target: TargetBrowserPkg | TargetRolldownPkg | TargetRolldownPkgWasi | TargetWorkerdPkg =
    (function determineTarget() {
      switch (process.env.TARGET) {
        case undefined:
        case 'rolldown':
          return 'rolldown-pkg';
        case 'browser':
          return 'browser-pkg';
        case 'rolldown-wasi':
          return 'rolldown-pkg-wasi';
        case 'workerd':
          return 'workerd-pkg';
        default:
          console.warn(`Unknown target: ${process.env.TARGET}, defaulting to 'rolldown-pkg'`);
          return 'rolldown-pkg';
      }
    })();

  const pkgRoot =
    target === 'browser-pkg'
      ? nodePath.resolve(__dirname, '../browser')
      : target === 'workerd-pkg'
        ? nodePath.resolve(__dirname, '../workerd')
        : __dirname;

  return {
    isCI: !!process.env.CI,
    isReleasingPkgInCI: !!process.env.RELEASING,
    target,
    pkgRoot,
    buildOutputDir: nodePath.resolve(pkgRoot, 'dist'),
    pkgJson: JSON.parse(fs.readFileSync(nodePath.resolve(pkgRoot, 'package.json'), 'utf-8')),
    desireWasmFiles: target === 'browser-pkg' || target === 'rolldown-pkg-wasi',
  };
})();

const bindingFile = nodePath.resolve('src/binding.cjs');
const bindingFileWasi = nodePath.resolve('src/rolldown-binding.wasi.cjs');
const bindingFileWasiBrowser = nodePath.resolve('src/rolldown-binding.wasi-browser.js');
// The Emscripten binding for web pages and workers (`build-binding --target wasm32-unknown-emscripten`).
const emscriptenWebDir = nodePath.resolve('src/emscripten-web');
// Its JavaScript glue for Node.js, which uses the real file system (`link-emscripten.mjs`).
const emscriptenNodeGlue = nodePath.resolve('src/emscripten-node/rolldown_binding.mjs');
// The entries of `@rolldown/workerd`: those of `rolldown` that work without Node.js.
const workerdEntries: Record<string, string> = {
  index: 'src/workerd/index.ts',
  'experimental-index': 'src/experimental-index.ts',
  'parse-ast-index': 'src/parse-ast-index.ts',
  'utils-index': 'src/utils-index.ts',
  'filter-index': 'src/filter-index.ts',
  'plugins-index': 'src/plugins-index.ts',
  'get-log-filter': 'src/get-log-filter.ts',
};
// Those that call the binding. Each has a file per platform, which starts the default instance first:
// `workerd/[name].mjs`, `node/[name].mjs` and, for web pages, `[name].mjs`.
const workerdBindingEntries = [
  'index',
  'experimental-index',
  'parse-ast-index',
  'plugins-index',
  'utils-index',
];
const defaultInstancePrefix = '\0default-instance:';

const threadedWasiLoaderArtifactDir = nodePath.resolve('artifacts/threaded-wasi-loaders');
const threadedWasiFiles = {
  binding: nodePath.resolve('src/rolldown-binding.wasi.cjs'),
  browserBinding: nodePath.resolve('src/rolldown-binding.wasi-browser.js'),
  worker: nodePath.resolve('src/wasi-worker.mjs'),
  browserWorker: nodePath.resolve('src/wasi-worker-browser.mjs'),
};
const commonRuntimeInputFile = nodePath.resolve(
  __dirname,
  '../../crates/rolldown_plugin_hmr/src/runtime/runtime-extra-dev-common.js',
);
const runtimeBaseInputFile = nodePath.resolve(
  __dirname,
  '../../crates/rolldown/src/runtime/runtime-base.js',
);
const defaultRuntimeInputFile = nodePath.resolve(
  __dirname,
  '../../crates/rolldown_plugin_hmr/src/runtime/runtime-extra-dev-default.js',
);

const configs: BuildOptions[] = [
  withShared({
    plugins: [patchBindingJs(), dts(), removeIncludeTagsFromDts()],
    output: {
      dir: buildMeta.buildOutputDir,
      format: 'esm',
      entryFileNames: `[name].mjs`,
      chunkFileNames: `shared/[name]-[hash].mjs`,
    },
  }),
];

if (buildMeta.target === 'browser-pkg') {
  let init = withShared({
    browserBuild: true,
    output: {
      dir: buildMeta.buildOutputDir,
      format: 'esm',
      entryFileNames: '[name].browser.mjs',
    },
  });
  init.transform ??= {};
  init.transform.define = {
    ...init.transform.define,
    // `experimental-index` now dependents on `logger` in cli to emit warning which require `process.env.ROLLDOWN_TEST` to initialize logger correctly.
    // But in browser build, we don't have `process.`, so we polyfill them
    'process.env.ROLLDOWN_TEST': 'false',
  };
  configs.push(init);
}

(async () => {
  // clean up unused files that may be left from previous builds
  fs.rmSync(buildMeta.buildOutputDir, { recursive: true, force: true });
  fs.mkdirSync(buildMeta.buildOutputDir, { recursive: true });

  if (buildMeta.target === 'workerd-pkg') {
    await bundleWorkerdEntries();
    fs.copyFileSync(
      nodePath.join(emscriptenWebDir, 'rolldown-binding.wasm32-emscripten.wasm'),
      nodePath.join(buildMeta.buildOutputDir, 'rolldown-binding.wasm32-emscripten.wasm'),
    );
    fs.copyFileSync(
      nodePath.resolve('src/workerd/wasm.d.ts'),
      nodePath.join(buildMeta.buildOutputDir, 'workerd-wasm.d.ts'),
    );
    return;
  }

  for (const config of configs) {
    await build(config);
  }
  if (buildMeta.target === 'browser-pkg') {
    await bundleBrowserWasiLoaders();
    await bundleThreadedWasiLoaders();
  }
  await buildRuntimeEntry();
  generateRuntimeTypes();
})();

function withShared({
  browserBuild: isBrowserBuild,
  ...options
}: { browserBuild?: boolean } & BuildOptions): BuildOptions {
  return {
    input: {
      index: './src/index',
      'plugins-index': './src/plugins-index',
      'utils-index': './src/utils-index',
      'experimental-index': './src/experimental-index',
      ...(!isBrowserBuild
        ? {
            cli: './src/cli/index',
            config: './src/config',
            'filter-index': './src/filter-index',
            'parse-ast-index': './src/parse-ast-index',
            'get-log-filter': './src/get-log-filter',
          }
        : {}),
    },
    platform: isBrowserBuild ? 'browser' : 'node',
    resolve: {
      extensions: ['.js', '.cjs', '.mjs', '.ts'],
    },
    external: [
      /@rolldown\/binding-.*/,
      /rolldown-binding\.wasi\.cjs/,
      ...Object.keys(buildMeta.pkgJson.dependencies ?? {}),
    ],
    // Do not move this line up or down, it's here for a reason
    ...options,
    plugins: [
      buildMeta.desireWasmFiles && resolveWasiBinding(isBrowserBuild),
      CopyAddonPlugin({
        isCI: buildMeta.isCI,
        isReleasingPkgInCI: buildMeta.isReleasingPkgInCI,
        desireWasmFiles: buildMeta.desireWasmFiles,
      }),
      isBrowserBuild && removeBuiltModules(),
      options.plugins,
    ],
    treeshake: {
      moduleSideEffects: [{ test: /\/signal-exit\//, sideEffects: false }],
    },
    transform: {
      target: 'node22',
      define: {
        'import.meta.browserBuild': String(isBrowserBuild),
        'import.meta.workerdBuild': 'false',
        __RUNTIME_STRING__: JSON.stringify(readDefaultDevRuntimeSource()),
      },
    },
  };
}

// Published consumers do not inherit the workspace `overrides` pin, so bundle
// the generated loaders last: every package-root condition must embed the exact
// emnapi runtime the release was built with.
async function bundleBrowserWasiLoaders() {
  await build({
    input: bindingFileWasiBrowser,
    platform: 'browser',
    output: {
      file: nodePath.join(buildMeta.buildOutputDir, nodePath.basename(bindingFileWasiBrowser)),
      format: 'esm',
      codeSplitting: false,
    },
    transform: {
      target: 'node22',
    },
  });

  await build({
    input: bindingFileWasi,
    platform: 'node',
    external: [/^node:/, /^@rolldown\/binding-wasm32-wasi(?:\/|$)/],
    output: {
      file: nodePath.join(buildMeta.buildOutputDir, nodePath.basename(bindingFileWasi)),
      format: 'cjs',
      codeSplitting: false,
    },
    transform: {
      target: 'node22',
    },
  });
}

async function bundleThreadedWasiLoaders() {
  fs.rmSync(threadedWasiLoaderArtifactDir, { recursive: true, force: true });
  fs.mkdirSync(threadedWasiLoaderArtifactDir, { recursive: true });

  const loaders: Array<{
    input: string;
    platform: 'browser' | 'node';
    format: 'cjs' | 'esm';
  }> = [
    {
      input: threadedWasiFiles.binding,
      platform: 'node',
      format: 'cjs',
    },
    {
      input: threadedWasiFiles.browserBinding,
      platform: 'browser',
      format: 'esm',
    },
    {
      input: threadedWasiFiles.worker,
      platform: 'node',
      format: 'esm',
    },
    {
      input: threadedWasiFiles.browserWorker,
      platform: 'browser',
      format: 'esm',
    },
  ];

  for (const { input, platform, format } of loaders) {
    await build({
      input,
      platform,
      external: platform === 'node' ? [/^node:/, /^@rolldown\/binding-wasm32-wasi(?:\/|$)/] : [],
      output: {
        file: nodePath.join(threadedWasiLoaderArtifactDir, nodePath.basename(input)),
        format,
        codeSplitting: false,
      },
      transform: {
        target: 'node22',
      },
    });
  }
}

// alias binding file to rolldown-binding.wasi.js and mark it as external
// skip redirection for .d.ts importers so the dts plugin can bundle types
function resolveWasiBinding(isBrowserBuild?: boolean): Plugin {
  return {
    name: 'resolve-wasi-binding',
    resolveId: {
      filter: { id: /\bbinding\b/ },
      async handler(id, importer, options) {
        const resolution = await this.resolve(id, importer, options);

        if (resolution?.id === bindingFile) {
          // Let .d.ts importers resolve normally so binding types get bundled inline
          if (importer && /\.d\.[cm]?ts$/.test(importer)) return resolution;
          const id = isBrowserBuild ? bindingFileWasiBrowser : bindingFileWasi;
          return { id, external: 'relative' };
        }

        return resolution;
      },
    },
  };
}

// `@rolldown/workerd` has no runtime dependencies, so the deferred loader, the
// Emscripten glue and `@emnapi/runtime` are inlined. The entries of a platform
// share chunks, so they share one binding proxy and one default instance.
// See internal-docs/workerd-managed-instance/implementation.md.
async function bundleWorkerdEntries() {
  const bindingEntries = (platform: 'workerd' | 'web' | 'node', dir: string) =>
    Object.fromEntries(
      workerdBindingEntries.map((name) => [
        dir + name,
        withDefaultInstance(platform, workerdEntries[name]),
      ]),
    );
  const output = {
    dir: buildMeta.buildOutputDir,
    format: 'esm',
    entryFileNames: '[name].mjs',
    chunkFileNames: 'shared/[name]-[hash].mjs',
  } as const;
  // When it is evaluated, `setup.ts` calls the binding, which is not ready then, and `signal-exit`
  // reads `process`, which workerd does not have.
  const treeshake = {
    moduleSideEffects: [{ test: /\/signal-exit\/|[\\/]src[\\/]setup\.ts$/, sideEffects: false }],
  };
  await build({
    input: {
      ...workerdEntries,
      ...bindingEntries('web', ''),
      ...bindingEntries('workerd', 'workerd/'),
    },
    platform: 'browser',
    external: ['@rolldown/workerd/rolldown.wasm'],
    output,
    plugins: [
      defaultInstanceModules(),
      aliasWorkerdPipelineModules(),
      removeGlueWasmUrl(),
      removeBuiltModules(),
    ],
    treeshake,
    transform: {
      target: 'es2022',
      define: {
        'import.meta.browserBuild': 'true',
        'import.meta.workerdBuild': 'true',
        // workerd has no `process`, and the logger init reads this flag.
        'process.env.ROLLDOWN_TEST': 'false',
        __RUNTIME_STRING__: JSON.stringify(readDefaultDevRuntimeSource()),
      },
    },
  });
  await build({
    input: {
      ...bindingEntries('node', 'node/'),
      'node/config': withDefaultInstance('node', 'src/config.ts'),
      'node/cli': 'src/cli/index.ts',
    },
    platform: 'node',
    output: { ...output, chunkFileNames: 'node/shared/[name]-[hash].mjs' },
    plugins: [
      workerdNodeModules(),
      defaultInstanceModules(),
      aliasWorkerdPipelineModules(),
      removeGlueWasmUrl(),
    ],
    treeshake,
    transform: {
      target: 'node22',
      define: {
        'import.meta.browserBuild': 'false',
        'import.meta.workerdBuild': 'false',
        __RUNTIME_STRING__: JSON.stringify(readDefaultDevRuntimeSource()),
      },
    },
  });
  await build({
    input: { ...workerdEntries, 'node/config': 'src/config.ts' },
    output,
    plugins: [dts({ dtsOnly: true }), removeIncludeTagsFromDts()],
  });
}

/** A module that starts the default instance of `platform`, then re-exports `file`. */
function withDefaultInstance(platform: 'workerd' | 'web' | 'node', file: string): string {
  return `${defaultInstancePrefix}${platform}:${file}`;
}

function defaultInstanceModules(): Plugin {
  return {
    name: 'default-instance-modules',
    resolveId: {
      filter: { id: /^\0default-instance:/ },
      handler: (id) => id,
    },
    load: {
      filter: { id: /^\0default-instance:/ },
      handler(id) {
        const [platform, file] = id.slice(defaultInstancePrefix.length).split(':');
        const start = nodePath.resolve(`src/workerd/start-default-instance-${platform}.ts`);
        return `import ${JSON.stringify(start)};\nexport * from ${JSON.stringify(nodePath.resolve(file))};\n`;
      },
    },
  };
}

function workerdNodeModules(): Plugin {
  const stat = 'var st = fs.fstatSync(i);';
  return {
    name: 'workerd-node-modules',
    resolveId: {
      filter: { id: /^\.\/(?:rolldown-binding\.wasm32-emscripten\.mjs|commands\/bundle)$/ },
      handler: (id) =>
        // The CLI sets the variables of `--environment` first, and the instance reads them once.
        id === './commands/bundle'
          ? withDefaultInstance('node', 'src/cli/commands/bundle.ts')
          : emscriptenNodeGlue,
    },
    transform: {
      filter: { id: /[\\/]rolldown_binding\.mjs$/ },
      handler(code) {
        if (!code.includes(stat)) this.error(`The Emscripten glue has no \`${stat}\``);
        // WebContainer has no `fstat` for stdin, stdout and stderr. They are character devices.
        return code.replace(
          stat,
          'var st; try { st = fs.fstatSync(i); } catch { st = { ino: i, mode: 0o20666 }; }',
        );
      },
    },
  };
}

// The names the generated Emscripten loader exports from the binding.
function readEmscriptenWebExports(): string[] {
  const loader = nodePath.join(emscriptenWebDir, 'rolldown-binding.emscripten.mjs');
  const names = [
    ...fs.readFileSync(loader, 'utf8').matchAll(/^const __napiExport\d+ = __napiExports\.(\w+)$/gm),
  ].map((match) => match[1]);
  if (names.length === 0) throw new Error(`${loader} exports no binding names`);
  return names;
}

// The workerd bundle must not touch a binding when it is evaluated: each call
// uses the instance that `withInstance()` entered, or the default instance.
// - `src/binding.cjs` -> `src/workerd/binding-proxy.ts`; the `transform` hook
//   appends one `lazyExport` per binding export that the proxy does not define,
//   marked pure so the unused ones tree-shake away
// - `src/binding-magic-string.ts` -> `src/workerd/magic-string-stub.ts` (the
//   real module changes a binding prototype when it is evaluated)
// - `src/utils/notify.ts` -> `src/workerd/notify-stub.ts` and
//   `src/api/watch/index.ts` -> `src/workerd/watch-stub.ts` (the binding has no
//   file watcher)
// The dts-only build omits this plugin so declarations keep coming from the
// real modules.
function aliasWorkerdPipelineModules(): Plugin {
  const proxyFile = nodePath.resolve('src/workerd/binding-proxy.ts');
  const aliases = new Map([
    [bindingFile, proxyFile],
    [
      nodePath.resolve('src/binding-magic-string.ts'),
      nodePath.resolve('src/workerd/magic-string-stub.ts'),
    ],
    [nodePath.resolve('src/utils/notify.ts'), nodePath.resolve('src/workerd/notify-stub.ts')],
    [nodePath.resolve('src/api/watch/index.ts'), nodePath.resolve('src/workerd/watch-stub.ts')],
  ]);
  return {
    name: 'alias-workerd-pipeline-modules',
    resolveId: {
      filter: { id: /binding|notify|watch/ },
      async handler(id, importer, options) {
        const resolution = await this.resolve(id, importer, options);
        if (!resolution) return resolution;
        const target = aliases.get(resolution.id);
        if (target) return { id: target };
        return resolution;
      },
    },
    transform: {
      filter: { id: /[\\/]workerd[\\/]binding-proxy\.ts$/ },
      handler(code) {
        const defined = new Set(
          [...code.matchAll(/^export (?:function|const) (\w+)/gm)].map((m) => m[1]),
        );
        const lazyExports = readEmscriptenWebExports()
          .filter((name) => !defined.has(name))
          .map(
            (name) => `export const ${name} = /* @__PURE__ */ lazyExport(${JSON.stringify(name)});`,
          );
        return `${code}\n${lazyExports.join('\n')}\n`;
      },
    },
  };
}

// This URL is never used here, but bundlers resolve it at build time, and the file is not there.
function removeGlueWasmUrl(): Plugin {
  const wasmUrl = /new URL\('[^']+\.wasm', import\.meta\.url\)\.href/;
  return {
    name: 'remove-glue-wasm-url',
    transform: {
      filter: { id: /[\\/]rolldown(?:-binding\.wasm32-emscripten|_binding)\.mjs$/ },
      handler(code) {
        if (!wasmUrl.test(code)) this.error('The Emscripten glue has no `.wasm` URL');
        return code.replace(wasmUrl, 'undefined');
      },
    },
  };
}

function removeBuiltModules(): Plugin {
  return {
    name: 'remove-built-modules',
    resolveId: {
      filter: { id: /^node:/ },
      handler(id, importer) {
        if (id === 'node:path') {
          return this.resolve('pathe');
        }
        if (
          id === 'node:os' ||
          id === 'node:worker_threads' ||
          id === 'node:url' ||
          id === 'node:fs/promises' ||
          id === 'node:fs' ||
          id === 'node:events' ||
          id === 'node:util'
        ) {
          // conditional import
          return { id, external: true, moduleSideEffects: false };
        }
        throw new Error(`Unresolved module: ${id} from ${importer}`);
      },
    },
  };
}

function patchBindingJs(): Plugin {
  return {
    name: 'patch-binding-js',
    transform: {
      filter: {
        id: 'src/binding.cjs',
      },
      handler(code) {
        return (
          code
            // inject binding auto download fallback for webcontainer
            .replace(
              '\nif (!nativeBinding) {',
              (s) =>
                `
if (!nativeBinding && globalThis.process?.versions?.["webcontainer"]) {
  try {
    nativeBinding = require('./webcontainer-fallback.cjs');
  } catch (err) {
    loadErrors.push(err)
  }
}
` + s,
            )
        );
      },
    },
  };
}

// Vite serves this file to the browser as is, so it must have no imports.
// See internal-docs/dev-engine/implementation.md
async function buildRuntimeEntry() {
  const helperNames = Object.keys(await import(pathToFileURL(runtimeBaseInputFile).href));
  await build({
    input: { 'experimental-runtime': commonRuntimeInputFile },
    platform: 'neutral',
    transform: {
      inject: Object.fromEntries(helperNames.map((name) => [name, [runtimeBaseInputFile, name]])),
    },
    output: {
      dir: buildMeta.buildOutputDir,
      format: 'esm',
      entryFileNames: '[name].mjs',
    },
  });
}

function generateRuntimeTypes() {
  const outputFile = nodePath.resolve(buildMeta.buildOutputDir, 'experimental-runtime.d.ts');

  console.log(styleText('green', '[build:done]'), 'Generating dts from', commonRuntimeInputFile);

  const commonRuntimeSource = fs.readFileSync(commonRuntimeInputFile, 'utf-8');
  const result = ts.transpileDeclaration(commonRuntimeSource, {
    compilerOptions: {
      ...getTsconfigCompilerOptionsForFile(commonRuntimeInputFile),
      noEmit: false,
      emitDeclarationOnly: true,
    },
    fileName: commonRuntimeInputFile,
  });

  if (result && result.outputText) {
    fs.writeFileSync(outputFile, result.outputText, 'utf-8');
    fs.copyFileSync(
      outputFile,
      nodePath.resolve(buildMeta.buildOutputDir, 'experimental-runtime-types.d.ts'),
    );
  } else {
    throw new Error('Failed to generate d.ts from runtime-extra-dev.js');
  }
}

function readDefaultDevRuntimeSource() {
  const commonRuntimeSource = fs.readFileSync(commonRuntimeInputFile, 'utf-8');
  const defaultRuntimeSource = fs.readFileSync(defaultRuntimeInputFile, 'utf-8');
  return `${commonRuntimeSource}\n${defaultRuntimeSource}`;
}

function getTsconfigCompilerOptionsForFile(file: string) {
  const tsconfigPath = ts.findConfigFile(file, (path) => ts.sys.fileExists(path));
  let compilerOptions = ts.getDefaultCompilerOptions();
  if (tsconfigPath) {
    const parsedConfig = ts.getParsedCommandLineOfConfigFile(tsconfigPath, undefined, {
      ...ts.sys,
      onUnRecoverableConfigFileDiagnostic(diag) {
        console.error(diag);
      },
    });
    if (!parsedConfig) throw new Error();
    if (parsedConfig.errors.length > 0) {
      throw new AggregateError(parsedConfig.errors);
    }
    compilerOptions = parsedConfig.options;
  }
  return compilerOptions;
}

/**
 * Removes {@include ...} tags from generated .d.ts files.
 * These tags are only used for the docs site and should not appear in the published types.
 */
function removeIncludeTagsFromDts(): Plugin {
  const includeTagRegex = /\s*\{@include\s+[^}]+\}/g;

  return {
    name: 'remove-include-tags-from-dts',
    generateBundle(_options, bundle) {
      for (const [fileName, output] of Object.entries(bundle)) {
        if (!fileName.endsWith('.d.ts') && !fileName.endsWith('.d.mts')) {
          continue;
        }
        if (output.type === 'asset') {
          this.warn(
            `Expected .d.ts files to be chunks, but found asset type for ${fileName} (type: ${output.type}).`,
          );
        } else if (output.type === 'chunk') {
          const matches = output.code.match(includeTagRegex);
          if (matches) {
            output.code = output.code.replace(includeTagRegex, '');
          }
        }
      }
    },
  };
}
