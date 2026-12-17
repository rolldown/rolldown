import type { Program } from '@oxc-project/types';
import type {
  BindingPluginContext,
  BindingPluginContextResolvedId,
  BindingPluginContextResolveOptions,
  BindingVitePluginCustom,
} from '../binding.cjs';
import type { LogHandler } from '../log/log-handler';
import { LOG_LEVEL_WARN } from '../log/logging';
import { error, logCycleLoading, logFailedValidation } from '../log/logs';
import type { OutputOptions } from '../options/output-options';
import { parseAst } from '../parse-ast-index';
import {
  type MinimalPluginContext,
  MinimalPluginContextImpl,
  createPluginContextSharedParts,
} from '../plugin/minimal-plugin-context';
import type { Extends, TypeAssert } from '../types/assert';
import type { ModuleInfo } from '../types/module-info';
import type { SourceMap } from '../types/rolldown-output';
import { bindingifySourcemap } from '../types/sourcemap';
import type { PartialNull } from '../types/utils';
import { type AssetSource, bindingAssetSource } from '../utils/asset-source';
import {
  bindingifyLogLevel,
  bindingifyPreserveEntrySignatures,
} from '../utils/bindingify-input-options';
import { isPathFragment, unreachable } from '../utils/misc';
import {
  normalizeUniqueModuleId,
  stringifyModuleId,
  type UniqueModuleId,
} from '../utils/module-id';
import type { ParserOptions } from '../utils/parse';
import type { BindingifyPluginArgs } from './bindingify-plugin';
import { fsModule, type RolldownFsModule } from './fs';
import type { CustomPluginOptions, ModuleOptions, ResolvedId } from './index';
import type { PluginContextData } from './plugin-context-data';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { Plugin } from './index';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { InputOptions } from '../options/input-options';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { PreRenderedAsset } from '../options/output-options';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { OutputAsset } from '../types/rolldown-output';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { ResolveIdExtraOptions } from '../index';
import { isSavableAsJson } from './savable-meta';

/**
 * Either a {@linkcode name} or a {@linkcode fileName} can be supplied.
 * If a {@linkcode fileName} is provided, it will be used unmodified as the name
 * of the generated file, throwing an error if this causes a conflict.
 * Otherwise, if a {@linkcode name} is supplied, this will be used as substitution
 * for `[name]` in the corresponding
 * {@linkcode OutputOptions.assetFileNames | output.assetFileNames} pattern, possibly
 * adding a unique number to the end of the file name to avoid conflicts.
 * If neither a {@linkcode name} nor {@linkcode fileName} is supplied, a default name will be used.
 *
 * @category Plugin APIs
 */
export interface EmittedAsset {
  type: 'asset';
  name?: string;
  fileName?: string;
  /**
   * Whether {@linkcode fileName} contains a content hash, so the file can be cached long-term.
   *
   * Pass `true` when the plugin writes a hashed {@linkcode fileName} itself.
   * Without it, the output asset reports `immutable: false`.
   *
   * Only used with {@linkcode fileName}.
   * For an asset named by `assetFileNames`, the output asset is `true` when the template expands `[hash]`.
   *
   * @default false
   * @since 1.4.0
   */
  immutable?: boolean;
  /**
   * An absolute path to the original file if this asset corresponds to a file on disk.
   *
   * This property will be passed on to subsequent plugin hooks that receive a
   * {@linkcode PreRenderedAsset} or an {@linkcode OutputAsset} like
   * {@linkcode Plugin.generateBundle | generateBundle}.
   * In watch mode, Rolldown will also automatically watch this file for changes and
   * trigger a rebuild if it changes. Therefore, it is not necessary to call
   * {@linkcode PluginContext.addWatchFile | this.addWatchFile} for this file.
   */
  originalFileName?: string;
  source: AssetSource;
}

/**
 * Either a {@linkcode name} or a {@linkcode fileName} can be supplied.
 * If a {@linkcode fileName} is provided, it will be used unmodified as the name
 * of the generated file, throwing an error if this causes a conflict.
 * Otherwise, if a {@linkcode name} is supplied, this will be used as substitution
 * for `[name]` in the corresponding
 * {@linkcode OutputOptions.chunkFileNames | output.chunkFileNames} pattern, possibly
 * adding a unique number to the end of the file name to avoid conflicts.
 * If neither a {@linkcode name} nor {@linkcode fileName} is supplied, a default name will be used.
 *
 * @category Plugin APIs
 */
export interface EmittedChunk {
  type: 'chunk';
  name?: string;
  fileName?: string;
  /**
   * When provided, this will override
   * {@linkcode InputOptions.preserveEntrySignatures | preserveEntrySignatures} for this particular
   * chunk.
   */
  preserveSignature?: 'strict' | 'allow-extension' | 'exports-only' | false;
  /**
   * The module id of the entry point of the chunk.
   *
   * It will be passed through build hooks just like regular entry points,
   * starting with {@linkcode Plugin.resolveId | resolveId}.
   */
  id: string;
  /**
   * The value to be passed to {@linkcode Plugin.resolveId | resolveId}'s {@linkcode importer} parameter when resolving the entry point.
   * This is important to properly resolve relative paths. If it is not provided,
   * paths will be resolved relative to the current working directory.
   */
  importer?: string;
}

/** @category Plugin APIs */
export interface EmittedPrebuiltChunk {
  type: 'prebuilt-chunk';
  fileName: string;
  /**
   * Whether {@linkcode fileName} contains a content hash, so the file can be cached long-term.
   *
   * Pass `true` when the plugin writes a hashed {@linkcode fileName} itself.
   * Without it, the output chunk reports `immutable: false`.
   *
   * @default false
   * @since 1.4.0
   */
  immutable?: boolean;
  /**
   * A semantic name for the chunk. If not provided, `fileName` will be used.
   */
  name?: string;
  /**
   * The code of this chunk.
   */
  code: string;
  /**
   * The list of exported variable names from this chunk.
   *
   * This should be provided if the chunk exports any variables.
   */
  exports?: string[];
  /**
   * The corresponding source map for this chunk.
   */
  map?: SourceMap;
  sourcemapFileName?: string;
  /**
   * The module id of the facade module for this chunk, if any.
   */
  facadeModuleId?: string;
  /**
   * Whether this chunk corresponds to an entry point.
   */
  isEntry?: boolean;
  /**
   * Whether this chunk corresponds to a dynamic entry point.
   */
  isDynamicEntry?: boolean;
}

/** @inline @category Plugin APIs */
export type EmittedFile = EmittedAsset | EmittedChunk | EmittedPrebuiltChunk;

/** @category Plugin APIs */
export interface PluginContextResolveOptions {
  /**
   * The value for {@linkcode ResolveIdExtraOptions.kind | kind} passed to
   * {@linkcode Plugin.resolveId | resolveId} hooks.
   */
  kind?: BindingPluginContextResolveOptions['importKind'];
  /**
   * The value for {@linkcode ResolveIdExtraOptions.isEntry | isEntry} passed to
   * {@linkcode Plugin.resolveId | resolveId} hooks.
   *
   * Unlike Rollup, it defaults to `false` even when no importer is passed.
   *
   * @default false
   */
  isEntry?: boolean;
  /**
   * Whether the {@linkcode Plugin.resolveId | resolveId} hook of the plugin from
   * which {@linkcode PluginContext.resolve | this.resolve} is called will be skipped
   * when resolving.
   *
   * {@include ./docs/plugin-context-resolve-skipself.md}
   *
   * @default true
   */
  skipSelf?: boolean;
  /**
   * Plugin-specific options.
   *
   * See [Custom resolver options section](https://rolldown.rs/apis/plugin-api/inter-plugin-communication#custom-resolver-options) for more details.
   */
  custom?: CustomPluginOptions;
  /**
   * The import attributes of the simulated import, passed to
   * {@linkcode Plugin.resolveId | resolveId} hooks as
   * {@linkcode ResolveIdExtraOptions.attributes | attributes}. Without
   * {@linkcode InputOptions.experimental | experimental.importAttributes}, hooks get `{}`, and
   * only an external result keeps them.
   *
   * @default {}
   */
  attributes?: Record<string, string>;
}

/** @inline */
export type GetModuleInfo = (moduleId: string) => ModuleInfo | null;

/** @category Plugin APIs */
export interface PluginContext extends MinimalPluginContext {
  /**
   * Provides abstract access to the file system.
   */
  fs: RolldownFsModule;
  /**
   * Emits a new file that is included in the build output.
   * You can emit chunks, prebuilt chunks or assets.
   *
   * {@include ./docs/plugin-context-emitfile.md}
   *
   * @returns A `referenceId` for the emitted file that can be used in various places to reference the emitted file.
   */
  emitFile(file: EmittedFile): string;
  /**
   * Get the file name of a chunk or asset that has been emitted via
   * {@linkcode emitFile | this.emitFile}.
   *
   * @returns The file name of the emitted file. Relative to {@linkcode OutputOptions.dir | output.dir}.
   */
  getFileName(referenceId: string): string;
  /**
   * Get all module ids in the current module graph.
   *
   * @returns
   * An iterator of module ids. It can be iterated via
   * ```js
   * for (const moduleId of this.getModuleIds()) {
   *   // ...
   * }
   * ```
   * or converted into an array via `Array.from(this.getModuleIds())`.
   */
  getModuleIds(): IterableIterator<string>;
  /**
   * Get additional information about the module in question.
   *
   * {@include ./docs/plugin-context-getmoduleinfo.md}
   *
   * @returns Module information for that module. `null` if the module could not be found.
   * @group Methods
   */
  getModuleInfo: GetModuleInfo;
  /**
   * Adds additional files to be monitored in watch mode so that changes to these files will trigger rebuilds.
   *
   * {@include ./docs/plugin-context-addwatchfile.md}
   */
  addWatchFile(
    /**
     * The path to be monitored.
     *
     * This can be an absolute path to a file or directory, or a path relative to the `cwd` option.
     */
    id: string,
  ): void;
  /**
   * Tells the persistent cache
   * ({@linkcode InputOptions.experimental | experimental.cache}) to save no result for the
   * module of the current hook call. The hooks of that module then run again in the next
   * build. The other modules still get saved results.
   *
   * Use it in a `resolveId`, `resolveDynamicImport`, `load` or `transform` hook that has
   * `cache: true`, when one call does something that Rolldown cannot do again without running
   * the hook. An example is a call that changes a variable of the plugin.
   *
   * It does nothing when the cache is off, and in a hook call that the cache does not record.
   *
   * This is an internal and experimental API for the persistent cache. The hook keeps the cache
   * on, and the call tells Rolldown not to save a result for the module of this call. The API
   * can change or be removed when the design of the cache changes.
   *
   * @example
   * ```js
   * transform: {
   *   cache: true,
   *   handler(code, id) {
   *     if (code.includes('__BUILD_TIME__')) {
   *       // The result is different in every build.
   *       this.markNotCacheable('uses the build time');
   *       return code.replaceAll('__BUILD_TIME__', String(Date.now()));
   *     }
   *   },
   * }
   * ```
   *
   * @internal
   * @experimental
   */
  markNotCacheable(
    /**
     * A short text that says why. Rolldown keeps it for debugging.
     */
    reason?: string,
  ): void;
  /**
   * Loads and parses the module corresponding to the given id, attaching additional
   * meta information to the module if provided. This will trigger the same
   * {@linkcode Plugin.load | load}, {@linkcode Plugin.transform | transform} and
   * {@linkcode Plugin.moduleParsed | moduleParsed} hooks as if the module was imported
   * by another module.
   *
   * {@include ./docs/plugin-context-load.md}
   */
  load(
    options: {
      /**
       * The module id, or the raw id and import attributes it is built from. A module id that
       * contains import attributes is split into them.
       *
       * Like in Rollup 5, the import attributes only come from `id`. The result of
       * {@linkcode PluginContext.resolve | this.resolve} has the raw id in `id`, so passing it as
       * is loads the module without its attributes. Pass
       * `{ ...resolved, id: { rawId: resolved.id, attributes: resolved.attributes } }` instead.
       */
      id: UniqueModuleId;
      resolveDependencies?: boolean;
    } & Partial<PartialNull<ModuleOptions>>,
  ): Promise<ModuleInfo>;
  /**
   * Use Rolldown's internal parser to parse code to an [ESTree-compatible](https://github.com/estree/estree) AST.
   */
  parse(input: string, options?: ParserOptions | null): Program;
  /**
   * Resolve imports to module ids (i.e. file names) using the same plugins that Rolldown uses,
   * and determine if an import should be external.
   *
   * When calling this function from a {@linkcode Plugin.resolveId | resolveId} hook, you should
   * always check if it makes sense for you to pass along the
   * {@link PluginContextResolveOptions | options}.
   *
   * @returns
   * If `Promise<null>` is returned, the import could not be resolved by Rolldown or any plugin
   * but was not explicitly marked as external by the user.
   * If an absolute external id is returned that should remain absolute in the output either
   * via the
   * {@linkcode InputOptions.makeAbsoluteExternalsRelative | makeAbsoluteExternalsRelative}
   * option or by explicit plugin choice in the {@linkcode Plugin.resolveId | resolveId} hook,
   * `external` will be `"absolute"` instead of `true`.
   */
  resolve(
    source: string,
    /**
     * The id of the importing module, or the raw id and import attributes it is built from.
     */
    importer?: UniqueModuleId,
    options?: PluginContextResolveOptions,
  ): Promise<ResolvedId | null>;
}

export class PluginContextImpl extends MinimalPluginContextImpl {
  fs: RolldownFsModule = fsModule;
  getModuleInfo: GetModuleInfo;
  private onLog: LogHandler;
  private outputOptions: OutputOptions;
  private data: PluginContextData;
  constructor(
    args: BindingifyPluginArgs,
    private context: BindingPluginContext,
    private currentLoadingModule?: string,
  ) {
    let onLog = args.onLog;
    let shared = args.contextSharedParts;
    if (args.pluginContextData.persistentCache) {
      // Logs are recorded through the context of this hook call.
      onLog = recordLogs(onLog, context);
      shared = createPluginContextSharedParts(
        onLog,
        args.logLevel,
        args.plugin.name!,
        args.watchMode,
      );
    }
    super(args.plugin.name!, shared);
    this.outputOptions = args.outputOptions;
    this.data = args.pluginContextData;
    this.onLog = onLog;
    this.getModuleInfo = (id: string) =>
      this.data.getModuleInfo(id, this.nativeContext, (moduleId) =>
        this.data.warnWriteAfterBuildEnd(moduleId, this.pluginName),
      );
  }

  /** @internal The native context of this hook call. */
  get nativeContext(): BindingPluginContext {
    return this.context;
  }

  public async load(
    options: {
      id: UniqueModuleId;
      resolveDependencies?: boolean;
    } & Partial<PartialNull<ModuleOptions>>,
  ): Promise<ModuleInfo> {
    // The loaded module is an input of this hook call that the persistent cache does not track.
    this.data.markNotCacheable(
      this.nativeContext,
      () => `plugin \`${this.pluginName}\` called \`this.load\``,
    );
    const { rawId, attributes, phase } = normalizeUniqueModuleId(options.id);
    const id = this.data.toModuleId(rawId, attributes, phase);
    if (id === this.currentLoadingModule) {
      this.onLog(LOG_LEVEL_WARN, logCycleLoading(this.pluginName, this.currentLoadingModule));
    }
    const resolveDependencies = options.resolveDependencies === true;
    const moduleInfo = this.data.getModuleInfo(id, this.nativeContext, (moduleId) =>
      this.data.warnWriteAfterBuildEnd(moduleId, this.pluginName),
    );
    // The code is set once the module is parsed, which can be before its imports are resolved.
    if (moduleInfo !== null && moduleInfo.code !== null && !resolveDependencies) {
      return moduleInfo;
    }

    const loadPromiseMap = resolveDependencies
      ? this.data.loadModuleWithDependenciesPromiseMap
      : this.data.loadModulePromiseMap;
    let loadPromise = loadPromiseMap.get(id);
    if (!loadPromise) {
      // The options apply only when this call creates the module.
      const moduleOptionsReceipt = this.data.saveResolutionOptions({ meta: options.meta || {} });
      loadPromise = this.nativeContext
        .load(rawId, attributes, options.moduleSideEffects ?? undefined, resolveDependencies, {
          packageJsonPath: options.packageJsonPath ?? undefined,
          moduleOptionsReceipt,
          sourcePhase: phase === 'source',
        })
        .catch(() => {
          // avoid reusing the promise if it's an error
          // because the error may happen only in non-supported hooks (e.g. `buildStart` hook)
          loadPromiseMap.delete(id);
          return null;
        });
      loadPromiseMap.set(id, loadPromise);
    }

    // The key comes with the load, while the build runs: a call that nobody awaits must not read
    // from the build after it, as the build may have finished then.
    const key = await loadPromise;
    return (
      key == null
        ? null
        : this.data.moduleInfoByKey(key, id, this.nativeContext, (moduleId) =>
            this.data.warnWriteAfterBuildEnd(moduleId, this.pluginName),
          )
    )!;
  }

  public async resolve(
    source: string,
    importer?: UniqueModuleId,
    options?: PluginContextResolveOptions,
  ): Promise<ResolvedId | null> {
    if (typeof importer === 'object' && importer !== null) {
      importer = stringifyModuleId(importer.rawId, importer.attributes, importer.phase);
    }
    let receipt: number | undefined = undefined;
    if (options != null) {
      receipt = this.data.saveResolveOptions(options);
    }
    const vitePluginCustom = Object.entries(options?.custom ?? {}).reduce(
      (acc, [key, value]) => {
        if (key.startsWith('vite:')) {
          (acc ??= {})[key as keyof BindingVitePluginCustom] = value;
        }
        return acc;
      },
      undefined as BindingVitePluginCustom | undefined,
    );
    let res: BindingPluginContextResolvedId | null;
    try {
      res = await this.nativeContext.resolve(source, importer, {
        importKind: options?.kind,
        custom: receipt,
        isEntry: options?.isEntry,
        skipSelf: options?.skipSelf,
        vitePluginCustom,
        attributes: options?.attributes,
      } satisfies Record<keyof BindingPluginContextResolveOptions, unknown>);
    } finally {
      if (receipt != null) {
        this.data.removeSavedResolveOptions(receipt);
      }
    }

    if (res == null) return null;
    // Only this resolution's own options, as in Rollup. It does not change the module.
    const { moduleOptionsReceipt, ...resolved } = res;
    const own = this.data.takeResolutionOptions(moduleOptionsReceipt);
    return {
      ...resolved,
      external:
        res.external === 'relative'
          ? unreachable(`The PluginContext resolve result external couldn't be 'relative'`)
          : res.external,
      meta: own?.meta ?? {},
      moduleSideEffects: res.moduleSideEffects ?? null,
      packageJsonPath: res.packageJsonPath,
    };
  }

  public emitFile: PluginContext['emitFile'] = (file): string => {
    if (file.type === 'prebuilt-chunk') {
      // Rollup validates prebuilt chunks in `FileEmitter#emitPrebuiltChunk` — `code`
      // first, then `fileName` — before either reaches the bundler. Without these the
      // values fall through to N-API, which reports the napi `Status` (`InvalidArg`,
      // `StringExpected`) as `pluginCode` instead of `VALIDATION_ERROR`.
      if (typeof file.code !== 'string') {
        return error(
          logFailedValidation(
            `Emitted prebuilt chunks need to have a valid string code, received "${file.code}".`,
          ),
        );
      }
      if (typeof file.fileName !== 'string' || isPathFragment(file.fileName)) {
        return error(
          logFailedValidation(
            `The "fileName" property of emitted prebuilt chunks must be strings that are neither absolute nor relative paths, received "${file.fileName}".`,
          ),
        );
      }
      return this.nativeContext.emitPrebuiltChunk({
        fileName: file.fileName,
        immutable: file.immutable,
        name: file.name,
        code: file.code,
        exports: file.exports,
        map: bindingifySourcemap(file.map),
        sourcemapFileName: file.sourcemapFileName,
        facadeModuleId: file.facadeModuleId,
        isEntry: file.isEntry,
        isDynamicEntry: file.isDynamicEntry,
      });
    }
    const validatedName = file.fileName || file.name;
    if (typeof validatedName === 'string' && isPathFragment(validatedName)) {
      return error(
        logFailedValidation(
          `The "fileName" or "name" properties of emitted chunks and assets must be strings that are neither absolute nor relative paths, received "${validatedName}".`,
        ),
      );
    }
    if (file.type === 'chunk') {
      return this.nativeContext.emitChunk({
        preserveEntrySignatures: bindingifyPreserveEntrySignatures(file.preserveSignature),
        ...file,
      });
    }
    const fnSanitizedFileName =
      file.fileName || typeof this.outputOptions.sanitizeFileName !== 'function'
        ? undefined
        : this.outputOptions.sanitizeFileName!(file.name || 'asset');
    const filename = file.fileName ? undefined : this.getAssetFileNames(file);
    return this.nativeContext.emitFile(
      {
        ...file,
        originalFileName: file.originalFileName || undefined,
        source: bindingAssetSource(file.source),
      },
      filename,
      fnSanitizedFileName,
    );
  };

  private getAssetFileNames(file: EmittedAsset): string | undefined {
    if (typeof this.outputOptions.assetFileNames === 'function') {
      return this.outputOptions.assetFileNames({
        type: 'asset',
        name: file.name,
        names: file.name ? [file.name] : [],
        originalFileName: file.originalFileName,
        originalFileNames: file.originalFileName ? [file.originalFileName] : [],
        source: file.source,
      });
    }
  }

  public getFileName(referenceId: string): string {
    return this.nativeContext.getFileName(referenceId);
  }

  public getModuleIds(): IterableIterator<string> {
    return this.data.getModuleIds(this.nativeContext);
  }

  public addWatchFile(id: string): void {
    this.nativeContext.addWatchFile(id);
  }

  public markNotCacheable(reason?: string): void {
    this.data.markNotCacheable(this.nativeContext, () =>
      typeof reason === 'string'
        ? reason
        : `plugin \`${this.pluginName}\` called \`this.markNotCacheable\``,
    );
  }

  public parse(input: string, options?: ParserOptions | null): Program {
    return parseAst(input, options);
  }
}

/**
 * Also gives each log to the persistent cache, which sends it to `onLog` again when it reuses
 * the result of this hook call.
 */
function recordLogs(onLog: LogHandler, context: BindingPluginContext): LogHandler {
  return (level, log) => {
    // A reuse sends the log again from its JSON text, so the log must be the same after a JSON
    // round trip. An `Error` in it, for example, would lose its `message`.
    if (isSavableAsJson(log)) {
      context.recordLog(bindingifyLogLevel(level), JSON.stringify(log));
    } else {
      context.markNotCacheable(`a log of a plugin changes when it is saved as JSON`);
    }
    onLog(level, log);
  };
}

/**
 * The `this` of a hook call. `ctx` is `null` when the plugin's context of this build is the one
 * that `args` keeps: each plugin has one context per build, as in Rollup. A new context object
 * comes for the first call of a build, and for each call that has its own state, such as a
 * `resolveId` call that skips plugins. See
 * internal-docs/bundler-data-lifecycle/implementation.md ("One context per plugin per build").
 */
export function createPluginContext(
  args: BindingifyPluginArgs,
  ctx: BindingPluginContext | null,
): PluginContextImpl {
  if (ctx === null) {
    return args.sharedContext ?? unreachable('The plugin context of this build is missing');
  }
  const context = new PluginContextImpl(args, ctx);
  if (ctx.ack()) {
    args.sharedContext = context;
  }
  return context;
}

/** The native context of a hook call whose `this` is a subclass. See `createPluginContext`. */
export function nativePluginContext(
  args: BindingifyPluginArgs,
  ctx: BindingPluginContext | null,
): BindingPluginContext {
  if (ctx === null) {
    return (args.sharedContext ?? unreachable('The plugin context of this build is missing'))
      .nativeContext;
  }
  if (ctx.ack()) {
    args.sharedContext = new PluginContextImpl(args, ctx);
  }
  return ctx;
}

function _assert() {
  // adding implements to class disallows extending PluginContext by declaration merging
  // instead check that PluginContextImpl is assignable to PluginContext here
  type _ = TypeAssert<Extends<PluginContextImpl, PluginContext>>;
}
