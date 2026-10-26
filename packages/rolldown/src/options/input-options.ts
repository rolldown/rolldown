import type {
  LogLevel,
  LogLevelOption,
  LogOrStringHandler,
  RolldownLog,
  RolldownLogWithString,
} from '../log/logging';
import type { RolldownPluginOption } from '../plugin';
import type { TreeshakingOptions } from '../types/module-side-effects';
import type { NullValue, StringOrRegExp } from '../types/utils';
import type { ChecksOptions } from './generated/checks-options';
import type { TransformOptions } from './transform-options';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { watch } from '../api/watch/index';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { Plugin } from '../plugin';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { RolldownBuild } from '../api/rolldown/rolldown-build';

/**
 * @inline
 */
export type InputOption = string | string[] | Record<string, string>;

/**
 * @param id The id of the module being checked.
 * @param parentId The id of the module importing the id being checked.
 * @param isResolved Whether the id has been resolved.
 * @returns Whether the module should be treated as external.
 */
export type ExternalOptionFunction = (
  id: string,
  parentId: string | undefined,
  isResolved: boolean,
) => NullValue<boolean>;

/** @inline */
export type ExternalOption = StringOrRegExp | StringOrRegExp[] | ExternalOptionFunction;

export interface ChunkOptimizationOptions {
  /**
   * Merge common chunks into existing entry chunks when it is safe.
   *
   * This can reduce the number of emitted chunks by moving shared/common modules
   * into an entry chunk that already depends on them. Rolldown only applies the
   * merge when it does not create a circular chunk dependency or change strict
   * entry export signatures. This pass also covers safe empty-facade cleanup.
   *
   * @default true
   * @since 1.0.1
   */
  mergeCommonChunks?: boolean;
  /**
   * Avoid emitting redundant chunk loads for dynamic entries.
   *
   * This pass can reduce dynamic-entry dependent chunks when the shared modules
   * are guaranteed to be loaded by every importer of that dynamic entry.
   *
   * @default true
   * @since 1.0.1
   */
  avoidRedundantChunkLoads?: boolean;
}

export type ModuleTypes = Record<
  string,
  | 'js'
  | 'jsx'
  | 'ts'
  | 'tsx'
  | 'json'
  | 'text'
  | 'base64'
  | 'dataurl'
  | 'binary'
  | 'empty'
  | 'css'
  | 'asset'
  | 'copy'
>;

export interface WatcherFileWatcherOptions {
  /**
   * Whether to use polling-based file watching instead of native OS events.
   *
   * Polling is useful for environments where native FS events are unreliable,
   * such as network mounts, Docker volumes, or WSL2.
   *
   * @default false
   */
  usePolling?: boolean;
  /**
   * Interval between each poll in milliseconds.
   *
   * This option is only used when {@linkcode usePolling} is `true`.
   *
   * @default 100
   */
  pollInterval?: number;
  /**
   * Whether to compare file contents for poll-based watchers.
   * When enabled, poll watchers will check file contents to determine if they actually changed.
   *
   * This option is only used when {@linkcode usePolling} is `true`.
   *
   * @default false
   */
  compareContentsForPolling?: boolean;
  /**
   * Whether to use debounced event delivery at the filesystem level.
   * This coalesces rapid filesystem events before they reach the build coordinator.
   * @default false
   * @since 1.0.0-rc.8
   */
  useDebounce?: boolean;
  /**
   * Debounce delay in milliseconds for fs-level debounced watchers.
   * Only used when {@linkcode useDebounce} is `true`.
   * @default 10
   * @since 1.0.0-rc.8
   */
  debounceDelay?: number;
  /**
   * Tick rate in milliseconds for the debouncer's internal polling.
   * Only used when {@linkcode useDebounce} is `true`.
   * When undefined, auto-selects 1/4 of debounceDelay.
   * @since 1.0.0-rc.8
   */
  debounceTickRate?: number;
}

export interface WatcherOptions {
  /**
   * Whether to skip the {@linkcode RolldownBuild.write | bundle.write()} step when a rebuild is triggered.
   * @default false
   */
  skipWrite?: boolean;
  /**
   * Configures how long Rolldown will wait for further changes until it triggers
   * a rebuild in milliseconds.
   *
   * Even if this value is set to 0, there's a small debounce timeout configured
   * in the file system watcher. Setting this to a value greater than 0 will mean
   * that Rolldown will only trigger a rebuild if there was no change for the
   * configured number of milliseconds. If several configurations are watched,
   * Rolldown will use the largest configured build delay.
   *
   * This option is useful if you use a tool that regenerates multiple source files
   * very slowly. Rebuilding immediately after the first change could cause Rolldown
   * to generate a broken intermediate build before generating a successful final
   * build, which can be confusing and distracting.
   *
   * @default 0
   */
  buildDelay?: number;
  /**
   * File watcher options for configuring how file changes are detected.
   */
  watcher?: WatcherFileWatcherOptions;
  /**
   * Filter to limit the file-watching to certain files.
   *
   * Strings are treated as glob patterns.
   * Note that this only filters the module graph but does not allow adding
   * additional watch files.
   *
   * @example
   * ```js
   * export default defineConfig({
   *   watch: {
   *     include: 'src/**',
   *   },
   * })
   * ```
   * @default []
   */
  include?: StringOrRegExp | StringOrRegExp[];
  /**
   * Filter to prevent files from being watched.
   *
   * Strings are treated as glob patterns, with relative globs resolved against
   * the build's {@linkcode InputOptions.cwd | cwd}.
   *
   * `exclude` is also passed to the underlying file watcher: a matching file,
   * or a directory whose contents all match a glob (such as
   * `'node_modules/**'`), is never watched or reported.
   *
   * @example
   * ```js
   * export default defineConfig({
   *   watch: {
   *     exclude: 'node_modules/**',
   *   },
   * })
   * ```
   * @default []
   */
  exclude?: StringOrRegExp | StringOrRegExp[];
  /**
   * An optional function that will be called immediately every time
   * a module changes that is part of the build.
   *
   * This is different from the {@linkcode Plugin.watchChange | watchChange} plugin hook, which is
   * only called once the running build has finished. This may for
   * instance be used to prevent additional steps from being performed
   * if we know another build will be started anyway once the current
   * build finished. This callback may be called multiple times per
   * build as it tracks every change.
   *
   * @param id The id of the changed module.
   */
  onInvalidate?: (id: string) => void;
  /**
   * Whether to clear the screen when a rebuild is triggered.
   * @default true
   */
  clearScreen?: boolean;
}

/** @inline */
type MakeAbsoluteExternalsRelative = boolean | 'ifRelativeSource';

export type DevModeOptions =
  | boolean
  | {
      host?: string;
      port?: number;
      implement?: string;
      lazy?: boolean;
      /**
       * Call the `hotUpdate` plugin hook. The `hotUpdate` option of `dev()` also turns it on.
       * @default false
       */
      hotUpdate?: boolean;
    };

export type OptimizationOptions = {
  /**
   * Inline imported constant values during bundling instead of preserving variable references.
   *
   * When enabled, constant values from imported modules will be inlined at their usage sites,
   * potentially reducing bundle size and improving runtime performance by eliminating variable lookups.
   *
   * **Options:**
   * - `true`: equivalent to `{ mode: 'all', pass: 1 }`, enabling constant inlining for all eligible constants with a single pass.
   * - `false`: Disable constant inlining
   * - `{ mode: 'smart' | 'all', pass?: number }`:
   *   - `mode: 'smart'`: Only inline constants in specific scenarios where it is likely to reduce bundle size and improve performance.
   *     Smart mode inlines constants in these specific scenarios:
   *     1. `if (test) {} else {}` - condition expressions in if statements
   *     2. `test ? a : b` - condition expressions in ternary operators
   *     3. `test1 || test2` - logical OR expressions
   *     4. `test1 && test2` - logical AND expressions
   *     5. `test1 ?? test2` - nullish coalescing expressions
   *  - `mode: 'all'`: Inline all imported constants wherever they are used.
   *  - `pass`: Number of passes to perform for inlining constants. `0` disables constant inlining.
   *
   * @example
   * ```js
   * // Input files:
   * // constants.js
   * export const API_URL = 'https://api.example.com';
   *
   * // main.js
   * import { API_URL } from './constants.js';
   * console.log(API_URL);
   *
   * // With inlineConst: true, the bundled output becomes:
   * console.log('https://api.example.com');
   *
   * // Instead of:
   * const API_URL = 'https://api.example.com';
   * console.log(API_URL);
   * ```
   *
   * @default { mode: 'smart', pass: 1 }
   * @since 1.0.0-beta.24
   */
  inlineConst?: boolean | { mode?: 'all' | 'smart'; pass?: number };

  /**
   * Use PIFE pattern for module wrappers.
   *
   * Enabling this option improves the start up performance of the generated bundle with the cost of a slight increase in bundle size.
   *
   * The wrappers of the modules that `import defer` evaluates lazily (see `experimental.importDefer`) use the PIFE pattern also with `platform: 'neutral'`. Set this option to `false` to turn it off for them too.
   *
   * {@include ./docs/optimization-pife-for-module-wrappers.md}
   *
   * @default
   * - `false` if the platform is `'neutral'`
   * - `true` for other platforms
   * @since 1.0.0-beta.30
   */
  pifeForModuleWrappers?: boolean;
};

/** @inline */
export type AttachDebugOptions = 'none' | 'simple' | 'full';

/** @inline */
type ChunkModulesOrder = 'exec-order' | 'module-id';

/** @inline */
export type OnLogFunction = (
  level: LogLevel,
  log: RolldownLog,
  defaultHandler: LogOrStringHandler,
) => void;

/** @inline */
export type OnwarnFunction = (
  warning: RolldownLog,
  defaultHandler: (warning: RolldownLogWithString | (() => RolldownLogWithString)) => void,
) => void;

export interface InputOptions {
  /**
   * Defines entries and location(s) of entry modules for the bundle. Relative paths are resolved based on the {@linkcode cwd} option.
   * {@include ./docs/input.md}
   */
  input?: InputOption;
  /**
   * The list of plugins to use.
   *
   * Falsy plugins will be ignored, which can be used to easily activate or deactivate plugins. Nested plugins will be flattened. Async plugins will be awaited and resolved.
   *
   * See [Plugin API document](https://rolldown.rs/apis/plugin-api) for more details about creating plugins.
   *
   * @example
   * ```js
   * import { defineConfig } from 'rolldown'
   *
   * export default defineConfig({
   *   plugins: [
   *     examplePlugin1(),
   *     // Conditional plugins
   *     process.env.ENV1 && examplePlugin2(),
   *     // Nested plugins arrays are flattened
   *     [examplePlugin3(), examplePlugin4()],
   *   ]
   * })
   * ```
   */
  plugins?: RolldownPluginOption;
  /**
   * Specifies which modules should be treated as external and not bundled. External modules will be left as import statements in the output.
   * {@include ./docs/external.md}
   */
  external?: ExternalOption;
  /**
   * Options for built-in module resolution feature.
   */
  resolve?: {
    /**
     * Substitute one package for another.
     *
     * One use case for this feature is replacing a node-only package with a browser-friendly package in third-party code that you don't control.
     *
     * @example
     * ```js
     * resolve: {
     *   alias: {
     *     '@': '/src',
     *     'utils': './src/utils',
     *   }
     * }
     * ```
     * > [!WARNING]
     * > `resolve.alias` will not call [`resolveId`](/reference/Interface.Plugin#resolveid) hooks of other plugin.
     * > If you want to call `resolveId` hooks of other plugin, use `viteAliasPlugin` from `rolldown/experimental` instead.
     * > You could find more discussion in [this issue](https://github.com/rolldown/rolldown/issues/3615)
     */
    alias?: Record<string, string[] | string | false>;
    /**
     * Fields in package.json to check for aliased paths.
     *
     * This option is expected to be used for `browser` field support.
     *
     * @default
     * - `[['browser']]` for `browser` platform
     * - `[]` for other platforms
     */
    aliasFields?: string[][];
    /**
     * Condition names to use when resolving exports in package.json.
     *
     * @default
     * Defaults based on platform and import kind:
     * - `browser` platform
     *   - `["import", "browser", "default"]` for import statements
     *   - `["require", "browser", "default"]` for require() calls
     * - `node` platform
     *   - `["import", "node", "default"]` for import statements
     *   - `["require", "node", "default"]` for require() calls
     * - `neutral` platform
     *   - `["import", "default"]` for import statements
     *   - `["require", "default"]` for require() calls
     */
    conditionNames?: string[];
    /**
     * Map of extensions to alternative extensions.
     *
     * With writing `import './foo.js'` in a file, you want to resolve it to `foo.ts` instead of `foo.js`.
     * You can achieve this by setting: `extensionAlias: { '.js': ['.ts', '.js'] }`.
     */
    extensionAlias?: Record<string, string[]>;
    /**
     * Fields in package.json to check for exports.
     *
     * @default `[['exports']]`
     */
    exportsFields?: string[][];
    /**
     * Extensions to try when resolving files. These are tried in order from first to last.
     *
     * @default `['.tsx', '.ts', '.jsx', '.js', '.json']`
     */
    extensions?: string[];
    /**
     * Fields in package.json to check for entry points.
     *
     * @default
     * Defaults based on platform:
     * - `node` platform: `['main', 'module']`
     * - `browser` platform: `['browser', 'module', 'main']`
     * - `neutral` platform: `[]`
     */
    mainFields?: string[];
    /**
     * Filenames to try when resolving directories.
     * @default ['index']
     */
    mainFiles?: string[];
    /**
     * Directories to search for modules.
     * @default ['node_modules']
     */
    modules?: string[];
    /**
     * Whether to follow symlinks when resolving modules.
     * @default true
     */
    symlinks?: boolean;
    /**
     * @deprecated Use the top-level {@linkcode tsconfig} option instead.
     */
    tsconfigFilename?: string;
  };
  /**
   * The working directory to use when resolving relative paths in the configuration.
   * @default process.cwd()
   */
  cwd?: string;
  /**
   * Expected platform where the code run.
   *
   *  When the platform is set to neutral:
   *    - When bundling is enabled the default output format is set to esm, which uses the export syntax introduced with ECMAScript 2015 (i.e. ES6). You can change the output format if this default is not appropriate.
   *    - The main fields setting is empty by default. If you want to use npm-style packages, you will likely have to configure this to be something else such as main for the standard main field used by node.
   *    - The conditions setting does not automatically include any platform-specific values.
   *
   * @default
   * - `'node'` if the format is `'cjs'`
   * - `'browser'` for other formats
   * {@include ./docs/platform.md}
   */
  platform?: 'node' | 'browser' | 'neutral';
  /**
   * When `true`, creates shim variables for missing exports instead of throwing an error.
   * @default false
   * {@include ./docs/shim-missing-exports.md}
   */
  shimMissingExports?: boolean;
  /**
   * Controls tree-shaking (dead code elimination).
   *
   * See the [In-depth Dead Code Elimination Guide](https://rolldown.rs/in-depth/dead-code-elimination) for more details.
   *
   * When `false`, tree-shaking will be disabled.
   * When `true`, it is equivalent to setting each options to the default value.
   *
   * @default true
   */
  treeshake?: boolean | TreeshakingOptions;
  /**
   * Controls the verbosity of console logging during the build.
   *
   * {@include ./docs/log-level.md}
   *
   * @default 'info'
   */
  logLevel?: LogLevelOption;
  /**
   * A function that intercepts log messages. If not supplied, logs are printed to the console.
   *
   * {@include ./docs/on-log.md}
   *
   * @example
   * ```js
   * export default defineConfig({
   *   onLog(level, log, defaultHandler) {
   *     if (log.code === 'CIRCULAR_DEPENDENCY') {
   *       return; // Ignore circular dependency warnings
   *     }
   *     if (level === 'warn') {
   *       defaultHandler('error', log); // turn other warnings into errors
   *     } else {
   *       defaultHandler(level, log); // otherwise, just print the log
   *     }
   *   }
   * })
   * ```
   */
  onLog?: OnLogFunction;
  /**
   * A function that will intercept warning messages.
   *
   * {@include ./docs/on-warn.md}
   *
   * @deprecated
   * This is a legacy API. Consider using {@linkcode onLog} instead for better control over all log types.
   *
   * {@include ./docs/on-warn-deprecation.md}
   */
  onwarn?: OnwarnFunction;
  /**
   * Maps file patterns to module types, controlling how files are processed.
   *
   * This is conceptually similar to [esbuild's `loader`](https://esbuild.github.io/api/#loader) option, allowing you to specify how each file extensions should be handled.
   *
   * See [the In-Depth Guide](https://rolldown.rs/in-depth/module-types) for more details.
   *
   * With {@linkcode InputOptions.experimental | experimental.importAttributes}, a `type` import
   * attribute of `json`, `text` or `bytes` wins over this option.
   *
   * @example
   * ```js
   * import { defineConfig } from 'rolldown'
   *
   * export default defineConfig({
   *   moduleTypes: {
   *     '.frag': 'text',
   *   }
   * })
   * ```
   */
  moduleTypes?: ModuleTypes;
  /**
   * Experimental features that may change in future releases and can introduce behavior change without a major version bump.
   * @experimental
   */
  experimental?: {
    /**
     * Enable Vite compatible mode.
     * @default false
     * @hidden This option is only meant to be used by Vite. It is not recommended to use this option directly.
     */
    viteMode?: boolean;
    /**
     * When enabled, `new URL()` calls will be transformed to a stable asset URL which includes the updated name and content hash.
     * It is necessary to pass `import.meta.url` as the second argument to the
     * `new URL` constructor, otherwise no transform will be applied.
     * :::warning
     * JavaScript and TypeScript files referenced via `new URL('./file.js', import.meta.url)` or `new URL('./file.ts', import.meta.url)` will **not** be transformed or bundled. The file will be copied as-is, meaning TypeScript files remain untransformed and dependencies are not resolved.
     *
     * The expected behavior for JS/TS files is still being discussed and may
     * change in future releases. See [#7258](https://github.com/rolldown/rolldown/issues/7258) for more context.
     * :::
     *
     * :::warning
     * In watch mode, if a plugin's `resolveId` returns a relative id for a file referenced by `new URL()`, changing that file does not trigger a rebuild unless `watch.watcher.usePolling` is `true`. Return an absolute id to avoid this.
     * :::
     * @example
     * ```js
     * // main.js
     * const url = new URL('./styles.css', import.meta.url);
     * console.log(url);
     *
     * // Example output after bundling WITHOUT the option (default)
     * const url = new URL('./styles.css', import.meta.url);
     * console.log(url);
     *
     * // Example output after bundling WITH `experimental.resolveNewUrlToAsset` set to `true`
     * const url = new URL('assets/styles-CjdrdY7X.css', import.meta.url);
     * console.log(url);
     * ```
     * @default false
     * @since 0.15.0
     */
    resolveNewUrlToAsset?: boolean;
    /**
     * Dev mode related options.
     * @hidden not ready for public usage yet
     */
    devMode?: DevModeOptions;
    /**
     * Control which order should be used when rendering modules in a chunk.
     *
     * Available options:
     * - `exec-order`: Almost equivalent to the topological order of the module graph, but specially handling when module graph has cycle.
     * - `module-id`: This is more friendly for gzip compression, especially for some JavaScript static asset lib (e.g. icon library)
     *
     * > [!NOTE]
     * > Try to sort the modules by their module id if possible (Since rolldown scope hoist all modules in the chunk, we only try to sort those modules by module id if we could ensure runtime behavior is correct after sorting).
     *
     * @default 'exec-order'
     * @since 1.0.0-beta.25
     */
    chunkModulesOrder?: ChunkModulesOrder;
    /**
     * Attach debug information to the output bundle.
     *
     * Available modes:
     * - `none`: No debug information is attached.
     * - `simple`: Attach a `// <module id>` comment where the code of each module starts, like esbuild and Bun. These comments could be removed by the minifier.
     * - `full`: Same as `simple`, and also attach comments that tell why each chunk exists. These chunk comments use legal comment syntax, so they won't be removed by the minifier.
     *
     * @since 1.0.0-beta.10
     * @default 'simple'
     *
     * {@include ./docs/experimental-attach-debug-info.md}
     */
    attachDebugInfo?: AttachDebugOptions;
    /**
     * Enables automatic generation of a chunk import map asset during build.
     *
     * This map includes chunks with hashed filenames. Entry keys use their facade module ID. Common chunks
     * use their name; later chunks with the same name use the smallest module key among their original members.
     * Module keys distinguish cwd-relative filesystem paths from verbatim non-path IDs.
     * Modules copied into a file by `inlineChunks` remain in `moduleIds` but do not
     * affect that file's key.
     * Keeping these keys independent of content hashes reduces cascading cache invalidation when
     * a dependency changes.
     *
     * Set `include` to map only the chunks whose name matches, which keeps the map small in a
     * large app. A string has to equal the chunk name. A regular expression is tested against
     * it. Chunks outside the map are imported by their content-hashed filename as usual.
     *
     * The output defaults to `importmap.json` unless overridden via `fileName`. A base URL prefix
     * (default `"/"`) can be applied to all paths. The resulting JSON is a valid import map and can be
     * directly injected into HTML via `<script type="importmap">`.
     *
     * @example
     * ```js
     * {
     *   experimental: {
     *     chunkImportMap: {
     *       baseUrl: '/',
     *       fileName: 'importmap.json'
     *     }
     *   },
     *   plugins: [
     *     {
     *       name: 'inject-import-map',
     *       generateBundle(_, bundle) {
     *         const chunkImportMap = bundle['importmap.json'];
     *         if (chunkImportMap?.type === 'asset') {
     *           const htmlPath = path.resolve('index.html');
     *           let html = fs.readFileSync(htmlPath, 'utf-8');
     *
     *           html = html.replace(
     *             /<script\s+type="importmap"[^>]*>[\s\S]*?<\/script>/i,
     *             `<script type="importmap">${chunkImportMap.source}</script>`
     *           );
     *
     *           fs.writeFileSync(htmlPath, html);
     *           delete bundle['importmap.json'];
     *         }
     *       }
     *     }
     *   ]
     * }
     * ```
     *
     * > [!TIP]
     * > If you want to learn more, you can check out the example here: [examples/chunk-import-map](https://github.com/rolldown/rolldown/tree/main/examples/chunk-import-map)
     *
     * @default false
     * @since 1.0.0-beta.28
     */
    chunkImportMap?:
      | boolean
      | { baseUrl?: string; fileName?: string; include?: StringOrRegExp | StringOrRegExp[] };

    /**
     * Selects which eligible ESM modules to wrap based on the predicted evaluation order of chunks.
     * ESM wrapping takes effect only when [`output.strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder)
     * is enabled. Setting `onDemandWrapping: true` with strict execution order disabled emits an
     * `INVALID_OPTION` warning.
     *
     * Combining on-demand wrapping with a positive
     * `output.codeSplitting.experimentalInlineCommonChunks.maxSize`, including `Infinity`, is an
     * error. A `maxSize` of `0` disables inline common chunks.
     *
     * If the predicted static chunk graph has a cycle reachable from an entry, Rolldown wraps all
     * eligible modules in that entry's expected execution order. If generated initializer imports
     * create a cycle, Rolldown also wraps eligible modules in the cyclic chunks and repeats the
     * check until the wrap plan stops growing.
     *
     * The object form means the same as `true`, and also accepts:
     *
     * - `commonjs`: Lower each CommonJS module that is safe to hoist into plain top-level
     *   bindings, with no `__commonJSMin` wrapper and no exports object. A module is safe to hoist
     *   when it writes its exports only as `exports.name = value` or `module.exports.name = value`,
     *   never uses the exports object as a value, and is reached only through static `import`
     *   (no `require()`, and it is not an entry). Unlike the rest of this option, `commonjs` works
     *   without `output.strictExecutionOrder`.
     *
     * @default false
     * @since 1.0.0-beta.28
     */
    onDemandWrapping?: boolean | { commonjs?: boolean };
    /**
     * Enable incremental build support. Required to be used with `watch` mode.
     * @default false
     * @since 1.0.0-beta.28
     */
    incrementalBuild?: boolean;
    /**
     * Control chunk optimizations.
     *
     * `true` enables both common-chunk merging and redundant dynamic chunk-load avoidance.
     * `false` disables all chunk optimizations. Use the object form to control
     * `mergeCommonChunks` and `avoidRedundantChunkLoads` separately.
     *
     * These optimizations are automatically disabled when any module uses top-level await (TLA) or contains TLA dependencies,
     * as they could affect execution order guarantees.
     *
     * @default true
     * @since 1.0.0-beta.59
     */
    chunkOptimization?: boolean | ChunkOptimizationOptions;
    /**
     * Control whether to enable lazy barrel optimization.
     *
     * Lazy barrel optimization avoids compiling unused re-export modules in side-effect-free barrel modules,
     * significantly improving build performance for large codebases with many barrel modules.
     *
     * This option is planned to be removed in the future. If you need to opt out, please open an issue
     * describing your use case so we can address it before the option is gone.
     *
     * @see {@link https://rolldown.rs/in-depth/lazy-barrel-optimization | Lazy Barrel Documentation}
     * @default false
     * @since 1.0.0-rc.2
     */
    lazyBarrel?: boolean;
    /**
     * Control whether to enable advanced tree shaking.
     *
     * Advanced tree shaking analyzes the whole module graph before chunking and keeps facts per
     * property path, not per top-level statement. It removes:
     *
     * - object properties that nothing reads,
     * - statements whose only work is a property read or a write that nothing observes,
     * - branches whose condition folds through a function call or a binding that is never written,
     * - functions and call arguments that only the removed code used.
     *
     * Getters that the program reads still run, live bindings stay live, and the
     * `moduleSideEffects`, `annotations`, and `manualPureFunctions` options keep their meanings.
     * Like Rollup, it keeps the code of a `try` block whose `catch` or `finally` discards a thrown
     * error. Set `treeshake.tryCatchDeoptimization` to `false` to analyze that code like other code.
     *
     * > [!WARNING]
     * > This is an experimental feature. A bug in the analysis can emit a bundle that runs but
     * > behaves differently. Please report any difference that you find.
     *
     * @default false
     */
    advancedTreeshaking?: boolean;
    /**
     * Make import attributes part of module identity, aligned with Rollup 5.
     *
     * A module imported with attributes, e.g. `import data from './data.json' with { type: 'json' }`,
     * gets the id `<rawId>?attributes=<encoded attributes>`, so the same file imported with
     * different attributes becomes different modules. The `type` attribute also selects a
     * built-in module type: `json`, `text` or `bytes`.
     *
     * Without this option, plugin hooks still have the `rawId` and `attributes` fields, but
     * `attributes` is always `{}` and the attributes a `resolveId` hook returns are ignored. An
     * external module keeps the attributes written in the source in both modes.
     *
     * @see {@link https://rolldown.rs/in-depth/import-attributes | Import Attributes}
     * @see {@link https://github.com/rolldown/rolldown/discussions/11217 | RFC}
     * @default false
     * @since 1.3.0
     */
    importAttributes?: boolean;
    /**
     * Keep the deferred evaluation of `import defer * as ns from './x'` and `import.defer('./x')`.
     *
     * When this option is on, a deferred module evaluates when a property of its namespace is
     * first accessed, not when its importer evaluates. When this option is off, Rolldown lowers
     * each deferred import to a normal import and emits a warning. Dev mode also lowers them.
     *
     * With `output.codeSplitting.inlineChunks`, an eager import and a deferred read of an
     * inlined module share one evaluation. Chunks that export a deferred namespace for
     * `import.defer()` stay separate.
     *
     * Some builds cannot keep deferred evaluation yet. In those builds Rolldown lowers every
     * deferred import to a normal import and emits a warning with the reason.
     *
     * In `esm` output, a deferred import of an external module stays `import defer` or
     * `import.defer()`, so the target runtime must support them.
     *
     * @see {@link https://github.com/rolldown/rolldown/discussions/11887 | RFC}
     * @see {@link https://github.com/rolldown/rolldown/issues/11980 | Tracking issue}
     * @see {@link https://github.com/tc39/proposal-defer-import-eval | Proposal}
     * @default false
     * @since 1.4.0
     */
    importDefer?: boolean;
    /**
     * Save the scan results of modules on disk, so that a new build can reuse them, for example
     * after a restart.
     *
     * A module gets a saved result only when every `resolveId`, `resolveDynamicImport`, `load`
     * and `transform` hook that ran for it has `cache: true`. When Rolldown reuses the result,
     * it does not call these hooks for the module again.
     *
     * `false` and no value both turn the cache off.
     *
     * @example
     * ```js
     * export default {
     *   plugins: [
     *     {
     *       name: 'my-plugin',
     *       transform: {
     *         cache: true,
     *         handler(code, id) {},
     *       },
     *     },
     *   ],
     *   experimental: {
     *     cache: {
     *       dir: 'node_modules/.cache/rolldown',
     *       buildDependencies: ['rolldown.config.js'],
     *     },
     *   },
     * }
     * ```
     *
     * @default false
     * @hidden not ready for public usage yet
     */
    cache?:
      | false
      | {
          /**
           * The directory of the cache. A relative path is resolved against `cwd`.
           */
          dir: string;
          /**
           * Rolldown removes cache data that no build used for this many milliseconds.
           *
           * Without a value, Rolldown removes nothing.
           */
          maxAge?: number;
          /**
           * A string for inputs that Rolldown cannot see, such as a value that a plugin reads
           * from `process.env`. When the string changes, no saved result is reused.
           */
          cacheKey?: string;
          /**
           * Files that the build depends on, such as the config file and the files it imports.
           * When the content of one of them changes, no saved result is reused.
           *
           * Rolldown does not follow the imports of these files, so list every file.
           */
          buildDependencies?: string[];
          /**
           * Paths of files that Rolldown treats as unchanged, so it does not read them to check
           * for changes. A string is a glob, and a `RegExp` is tested against the path with
           * forward slashes.
           *
           * Use it only when a change to these files also changes a file in
           * `buildDependencies`. For example, match the files in `node_modules` and list the
           * lock file of the package manager. Rolldown ignores this option when
           * `resolve.symlinks` is `false`.
           */
          assumeUnchanged?: (string | RegExp)[];
          /**
           * Treat hooks that do not set `cache` as if they had `cache: true`. A hook with
           * `cache: false` is never cached.
           *
           * Rolldown cannot check this, so the build result can be wrong. Use it only for tests
           * and measurements. The `resolveId` value also applies to `resolveDynamicImport`.
           */
          assumeCacheableHooks?: {
            /** @default false */
            resolveId?: boolean;
            /** @default false */
            load?: boolean;
            /** @default false */
            transform?: boolean;
          };
        };
    /**
     * Control how the output gets the `WebAssembly.Module` of a bundled `.wasm` file that is
     * imported in the source phase (`import source mod from './mod.wasm'` or
     * `import.source('./mod.wasm')`).
     *
     * Rolldown emits the `.wasm` file as an asset. Available options:
     * - `preserve`: Keeps the source phase import: `import source mod from './assets/mod-[hash].wasm'`
     *   (and `import.source('./assets/mod-[hash].wasm')` for the dynamic form). The runtime must
     *   support source phase imports of WebAssembly, as recent Node.js versions and Cloudflare
     *   Workers do (on Cloudflare Workers, `import.source()` requires a compatibility date of
     *   `2026-11-17` or later). Needs the `esm` format.
     * - `default-import`: Imports the asset with a default import: `import mod from './assets/mod-[hash].wasm'`.
     *   For runtimes and tools that support only a default import of a `.wasm` file, which gives its
     *   `WebAssembly.Module`. Needs the `esm` format.
     * - `fetch`: Fetches the asset and compiles it with `WebAssembly.compileStreaming` when
     *   supported and the response has the `application/wasm` MIME type, falling back to
     *   `response.arrayBuffer()` and `WebAssembly.compile` otherwise. Uses top-level await, so it
     *   needs the `esm` format.
     * - `fs`: `new WebAssembly.Module(readFileSync(url), compileOptions)` with `node:fs`. Works in
     *   every format. The default file URL needs `import.meta.url`, so outside the `esm` format and
     *   the `cjs` format with the `node` platform, a `resolveFileUrl` hook must give the URL.
     *
     * Both `fetch` and `fs` pass `{ builtins: ['js-string'], importedStringConstants: 'wasm:js/string-constants' }`
     * as compile options to match native `import source`.
     *
     * Source phase imports of external modules always stay as they are.
     *
     * The `platform` is `browser` by default for every format except `cjs`, so an `esm` build gets
     * `fetch`. Node.js cannot `fetch` a `file:` URL, so set `platform: 'node'` for an `esm` build
     * that runs on Node.js.
     *
     * @see {@link https://rolldown.rs/in-depth/source-phase-imports | Source Phase Imports Documentation}
     * @default `'fetch'` for the `browser` platform, `'fs'` for the `node` platform, and `'preserve'` for the `neutral` platform
     * @since 1.5.0
     */
    wasmSourcePhase?: 'preserve' | 'default-import' | 'fetch' | 'fs';
  };
  /**
   * Configure how the code is transformed. This process happens after the `transform` hook.
   *
   * @example
   * **Enable legacy decorators**
   * ```js
   * export default defineConfig({
   *   transform: {
   *     decorator: {
   *       legacy: true,
   *     },
   *   },
   * })
   * ```
   * Note that if you have correct `tsconfig.json` file, Rolldown will automatically detect and enable legacy decorators support.
   *
   * {@include ./docs/transform.md}
   */
  transform?: TransformOptions;
  /**
   * Watch mode related options.
   *
   * These options only take effect when running with the [`--watch`](/apis/cli#w-watch) flag, or using {@linkcode watch | watch()} API.
   *
   * {@include ./docs/watch.md}
   *
   * @experimental
   */
  watch?: WatcherOptions | false;
  /**
   * Controls which warnings are emitted during the build process. Each option can be set to `true` (emit warning) or `false` (suppress warning).
   */
  checks?: ChecksOptions;
  /**
   * Determines if absolute external paths should be converted to relative paths in the output.
   *
   * This does not only apply to paths that are absolute in the source but also to paths that are resolved to an absolute path by either a plugin or Rolldown core.
   *
   * {@include ./docs/make-absolute-externals-relative.md}
   */
  makeAbsoluteExternalsRelative?: MakeAbsoluteExternalsRelative;
  /**
   * Devtools integration options.
   *
   * In the default `'full'` mode, Rolldown writes JSON-lines devtools output under
   * `node_modules/.rolldown/{session_id}/`, resolved against {@linkcode cwd}.
   * Consumers can parse the output with `@rolldown/debug` after
   * `await bundle.close()` resolves.
   *
   * `sessionId` replaces the generated session id. It must be one path segment: not empty, not
   * `.` or `..`, and without `/`, `\` or NUL. Rolldown does not check that it is unique: give each
   * bundler that runs at the same time its own `sessionId`, or their devtools output mixes.
   * The name `unknown-session` is reserved regardless of case.
   *
   * In `'report'` mode, Rolldown writes a small build report instead of the multi-GB
   * `logs.json`: Markdown views, `metrics.json` with a build-over-build `delta`,
   * `module-graph.json`, `chunk-graph.json` and `history.jsonl`. The report goes to
   * `node_modules/.rolldown/report/<output dir>`, resolved against {@linkcode cwd}, where
   * `<output dir>` is the output folder relative to `cwd` (each `..` becomes `__`). Rolldown
   * writes it when the bundle closes. `watch()` and the dev engine write no report. See the
   * [Build Report guide](/in-depth/build-report) for the files and how to compare builds.
   *
   * @experimental
   * @since 1.0.0-beta.58
   */
  devtools?: {
    sessionId?: string;
    /**
     * `'full'` (default): write JSON-lines devtools logs.
     * `'report'`: write a small build report to `node_modules/.rolldown/report/` instead.
     * Any other value fails the build.
     *
     * @since 1.2.16
     */
    mode?: 'full' | 'report';
  };
  /**
   * Controls how entry chunk exports are preserved.
   *
   * This determines whether Rolldown needs to create facade chunks (additional wrapper chunks) to maintain the exact export signatures of entry modules, or whether it can combine entry modules with other chunks for optimization.
   *
   * @default `'exports-only'`
   * {@include ./docs/preserve-entry-signatures.md}
   */
  preserveEntrySignatures?: false | 'strict' | 'allow-extension' | 'exports-only';
  /**
   * Configure optimization features for the bundler.
   *
   * @since 1.0.0-beta.24
   */
  optimization?: OptimizationOptions;
  /**
   * The value of `this` at the top level of each module. **Normally, you don't need to set this option.**
   * @default undefined
   * @example
   * **Set custom context**
   * ```js
   * export default {
   *   context: 'globalThis',
   *   output: {
   *     format: 'iife',
   *   },
   * };
   * ```
   * {@include ./docs/context.md}
   */
  context?: string;
  /**
   * Configures TypeScript configuration file resolution and usage.
   * {@include ./docs/tsconfig.md}
   * @default true
   * @since 1.0.0-beta.34
   */
  tsconfig?: boolean | string;
}

interface OverwriteInputOptionsForCli {
  external?: string[];
  treeshake?: boolean;
}

export type InputCliOptions = Omit<
  InputOptions,
  | keyof OverwriteInputOptionsForCli
  | 'input'
  | 'plugins'
  | 'onwarn'
  | 'onLog'
  | 'resolve'
  | 'experimental'
  | 'watch'
> &
  OverwriteInputOptionsForCli;
