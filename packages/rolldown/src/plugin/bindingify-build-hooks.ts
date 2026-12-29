import type { Program } from '@oxc-project/types';
import path from 'node:path';
import type {
  BindingHookFilter,
  BindingHookLoadOutput,
  BindingHookResolveIdOutput,
  BindingHookTransformOutput,
  BindingPluginContext,
  BindingPluginOptions,
  BindingTransformHookExtraArgs,
  BindingTransformPluginContext,
} from '../binding.cjs';
import { createMagicString, RolldownMagicString } from '../binding-magic-string';
import { parseAst } from '../parse-ast-index';
import { bindingifySourcemap, type ExistingRawSourceMap } from '../types/sourcemap';
import { aggregateBindingErrorsIntoJsError } from '../utils/error';
import { discardResult, isPromiseLike } from '../utils/misc';
import { transformModuleInfo } from '../utils/transform-module-info';
import { copySourcemapObject, prepareTransformHookSourcemap } from '../utils/transform-sourcemap';
import {
  bindingifyLoadFilter,
  bindingifyResolveIdFilter,
  bindingifyTransformFilter,
} from './bindingify-hook-filter';
import type { BindingifyPluginArgs } from './bindingify-plugin';
import { bindingifyHook, type PluginHookWithBindingExt } from './bindingify-plugin-hook-meta';
import type {
  CustomPluginOptions,
  LoadExtraOptions,
  LoadResult,
  PluginHooks,
  ResolveIdExtraOptions,
  TransformExtraOptions,
  ResolveIdResult,
  SourceDescription,
  TransformResult,
} from './index';
import { LoadPluginContextImpl } from './load-plugin-context';
import { createPluginContext, type PluginContextImpl } from './plugin-context';
import { TransformPluginContextImpl } from './transform-plugin-context';

export function bindingifyBuildStart(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['buildStart']> {
  return bindingifyHook(args.plugin.buildStart, ({ handler }) => ({
    plugin: (ctx, opts) => {
      const context = createPluginContext(args, ctx);
      const load = context.load.bind(context);
      let inBuildStart = true;
      context.load = (options) => {
        if (inBuildStart) {
          return Promise.reject(
            new Error('`this.load` is not supported in the `buildStart` hook.'),
          );
        }
        return load(options);
      };
      try {
        const result = discardResult(
          handler.call(context, args.pluginContextData.getInputOptions(opts)),
        );
        if (isPromiseLike(result)) {
          return Promise.resolve(result).finally(() => {
            inBuildStart = false;
          });
        }
        inBuildStart = false;
      } catch (error) {
        inBuildStart = false;
        throw error;
      }
    },
  }));
}
export function bindingifyBuildEnd(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['buildEnd']> {
  return bindingifyHook(args.plugin.buildEnd, ({ handler }) => ({
    plugin: (ctx, err) => {
      return discardResult(
        handler.call(
          createPluginContext(args, ctx),
          err ? aggregateBindingErrorsIntoJsError(err) : undefined,
        ),
      );
    },
  }));
}

export function bindingifyResolveId(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['resolveId'], BindingHookFilter | undefined> {
  const hook = args.plugin.resolveId as unknown as PluginHooks['resolveId'];
  return bindingifyHook(hook, ({ handler, options }) => ({
    plugin: (ctx, specifier, importer, extraOptions) => {
      const contextResolveOptions =
        extraOptions.custom != null
          ? args.pluginContextData.getSavedResolveOptions(extraOptions.custom)
          : undefined;

      // A new object per call, completed in place: same keys and order as a spread copy.
      const options = extraOptions as unknown as ResolveIdExtraOptions;
      options.custom = contextResolveOptions?.custom;
      options.attributes ??= {};
      options.importerRawId ??= importer ?? undefined;
      options.importerAttributes ??= {};
      // The binding sends `importerSourcePhase` only when it is `true`, so the `delete` runs only
      // for an importer that is a source module.
      if (extraOptions.importerSourcePhase) {
        delete extraOptions.importerSourcePhase;
        options.importerPhase = 'source';
      } else {
        options.importerPhase = 'evaluation';
      }
      const ret = handler.call(
        createPluginContext(args, ctx),
        specifier,
        importer ?? undefined,
        options,
      );
      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) =>
          bindingifyResolveIdResult(args, ret, ctx, specifier),
        );
      }
      return bindingifyResolveIdResult(args, ret, ctx, specifier);
    },
    filter: bindingifyResolveIdFilter(options.filter),
  }));
}

function bindingifyResolveIdResult(
  args: BindingifyPluginArgs,
  ret: ResolveIdResult,
  ctx: BindingPluginContext,
  specifier: string,
): BindingHookResolveIdOutput | undefined {
  if (ret == null) {
    return;
  }
  if (ret === false) {
    return {
      id: specifier,
      external: true,
      normalizeExternalId: true,
    };
  }
  if (typeof ret === 'string') {
    return { id: ret, normalizeExternalId: false };
  }

  return {
    id: ret.id,
    external: ret.external,
    normalizeExternalId: false,
    moduleSideEffects: ret.moduleSideEffects ?? undefined,
    packageJsonPath: ret.packageJsonPath,
    attributes: ret.attributes,
    moduleOptionsReceipt: args.pluginContextData.saveResolutionOptions({ meta: ret.meta || {} }),
    metaEntries: args.pluginContextData.metaToSave(ctx, args.plugin.name, 'resolveId', ret.meta),
  };
}

export function bindingifyResolveDynamicImport(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['resolveDynamicImport']> {
  return bindingifyHook(args.plugin.resolveDynamicImport, ({ handler }) => ({
    plugin: (ctx, specifier, importer, extraOptions) => {
      const attributes = extraOptions.attributes ?? {};
      const ret = handler.call(createPluginContext(args, ctx), specifier, importer ?? undefined, {
        attributes,
        importerRawId: extraOptions.importerRawId ?? importer ?? undefined,
        importerAttributes: extraOptions.importerAttributes ?? {},
        importerPhase: extraOptions.importerSourcePhase ? 'source' : 'evaluation',
      });
      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) =>
          bindingifyResolveDynamicImportResult(args, ret, ctx, specifier),
        );
      }
      return bindingifyResolveDynamicImportResult(args, ret, ctx, specifier);
    },
  }));
}

function bindingifyResolveDynamicImportResult(
  args: BindingifyPluginArgs,
  ret: ResolveIdResult,
  ctx: BindingPluginContext,
  specifier: string,
): BindingHookResolveIdOutput | undefined {
  if (ret == null) {
    return;
  }
  if (ret === false) {
    return {
      id: specifier,
      external: true,
    };
  }
  if (typeof ret === 'string') {
    return {
      id: ret,
    };
  }

  const result: BindingHookResolveIdOutput = {
    id: ret.id,
    external: ret.external,
    packageJsonPath: ret.packageJsonPath,
    attributes: ret.attributes,
    moduleOptionsReceipt: args.pluginContextData.saveResolutionOptions({ meta: ret.meta || {} }),
    metaEntries: args.pluginContextData.metaToSave(
      ctx,
      args.plugin.name,
      'resolveDynamicImport',
      ret.meta,
    ),
  };

  if (ret.moduleSideEffects !== null) {
    result.moduleSideEffects = ret.moduleSideEffects;
  }

  return result;
}

const kTransformMetaState: unique symbol = Symbol('__transform_meta_state__');

interface TransformMetaState {
  code: string;
  meta: Pick<TransformExtraOptions, 'moduleType'>;
  magicString: RolldownMagicString | undefined;
  ast: Program | undefined;
}

interface TransformMetaCarrier {
  [kTransformMetaState]?: TransformMetaState;
}

const TRANSFORM_MAGIC_STRING_DESC: PropertyDescriptor = {
  get(this: TransformMetaCarrier): RolldownMagicString | undefined {
    const state = this?.[kTransformMetaState];
    if (!state) return undefined;
    return (state.magicString ??= createMagicString(state.code));
  },
};

const TRANSFORM_AST_DESC: PropertyDescriptor = {
  get(this: TransformMetaCarrier): Program | undefined {
    const state = this?.[kTransformMetaState];
    if (!state) return undefined;
    return (state.ast ??= parseTransformAst(state.code, state.meta.moduleType));
  },
};

/**
 * The `meta` argument of the `transform` hook. `magicString` and `ast` are own, non-enumerable
 * getters backed by shared descriptors and a non-enumerable symbol state slot, so a copy that
 * includes symbol property descriptors still has them and V8 reuses accessor transitions across
 * `transform` calls. A literal with the binding's keys, in the same order as a spread copy, keeps
 * a fixed object shape. `satisfies` makes a key added to the binding a type error. `phase` takes
 * the place of the binding's `sourcePhase`.
 */
function createTransformHookMeta(
  bindingMeta: BindingTransformHookExtraArgs,
  id: string,
  code: string,
): TransformExtraOptions {
  const phase: 'source' | 'evaluation' = bindingMeta.sourcePhase ? 'source' : 'evaluation';
  const meta: TransformExtraOptions = {
    moduleType: bindingMeta.moduleType,
    rawId: bindingMeta.rawId ?? id,
    attributes: bindingMeta.attributes ?? {},
    phase,
  } satisfies Record<
    Exclude<keyof BindingTransformHookExtraArgs, 'sourcePhase'> | 'phase',
    unknown
  >;
  const state: TransformMetaState = { code, meta, magicString: undefined, ast: undefined };
  Object.defineProperty(meta, kTransformMetaState, { value: state });
  Object.defineProperty(meta, 'magicString', TRANSFORM_MAGIC_STRING_DESC);
  Object.defineProperty(meta, 'ast', TRANSFORM_AST_DESC);
  return meta;
}

function parseTransformAst(code: string, moduleType: string): Program {
  let lang: 'js' | 'jsx' | 'tsx' | 'ts' = 'js';
  switch (moduleType) {
    case 'js':
    case 'jsx':
    case 'ts':
    case 'tsx':
      lang = moduleType;
  }
  return parseAst(code, { astType: moduleType.includes('ts') ? 'ts' : 'js', lang });
}

export function bindingifyTransform(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['transform'], BindingHookFilter | undefined> {
  return bindingifyHook(args.plugin.transform, ({ handler, options }) => ({
    plugin: (ctx, code, id, bindingMeta) => {
      const meta = createTransformHookMeta(bindingMeta, id, code);
      const transformCtx = new TransformPluginContextImpl(args, ctx, id, code);
      const ret = handler.call(transformCtx, code, id, meta);

      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) =>
          bindingifyTransformResult(args, ret, ctx, transformCtx, id),
        );
      }
      return bindingifyTransformResult(args, ret, ctx, transformCtx, id);
    },
    filter: bindingifyTransformFilter(options.filter),
  }));
}

function bindingifyTransformResult(
  args: BindingifyPluginArgs,
  ret: TransformResult,
  ctx: BindingTransformPluginContext,
  pluginContext: PluginContextImpl,
  id: string,
): BindingHookTransformOutput | undefined {
  if (ret == null) {
    return undefined;
  }

  if (typeof ret === 'string') {
    return { code: ret };
  }

  recordModuleMeta(args, pluginContext, 'transform', ret.meta);
  args.pluginContextData.updateModuleMeta(id, ret.meta ?? {});

  let normalizedCode: string | undefined = undefined;
  let map = ret.map;
  if (typeof ret.code === 'string') {
    normalizedCode = ret.code;
  } else if (ret.code instanceof RolldownMagicString) {
    let magicString = ret.code as RolldownMagicString;
    normalizedCode = magicString.toString();
    // Rolldown generates the map from the MagicString only when the hook returns no `map`,
    // the same as in `renderChunk`. An own `map` or `map: null` is used as it is. A
    // generated map in addition to an own map would apply the edits of this step two times.
    if (ret.map === undefined) {
      // The map generated from the MagicString takes the place of `ret.map`.
      // Rust returns it here unless sourcemaps are both enabled.
      // Then it is generated natively and the Rust side already knows about it.
      map = ctx.sendMagicString(magicString) ?? undefined;
    }
  }

  return {
    code: normalizedCode,
    // Preserve the `map: null` (intentional opt-out) vs `map: undefined`
    map:
      bindingifySourcemap(prepareTransformHookSourcemap(map)) ??
      (ret.map === null ? null : undefined),
    moduleSideEffects: ret.moduleSideEffects ?? undefined,
    declaredModuleSize: ret.declaredModuleSize,
    moduleType: ret.moduleType,
  };
}

export function bindingifyLoad(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['load'], BindingHookFilter | undefined> {
  return bindingifyHook(args.plugin.load, ({ handler, options }) => ({
    plugin: (ctx, id, bindingExtraOptions) => {
      const extraOptions: LoadExtraOptions = bindingExtraOptions
        ? {
            rawId: bindingExtraOptions.rawId,
            attributes: bindingExtraOptions.attributes,
            phase: bindingExtraOptions.sourcePhase ? 'source' : 'evaluation',
          }
        : { rawId: id, attributes: {}, phase: 'evaluation' };
      const loadCtx = new LoadPluginContextImpl(args, ctx, id);
      const ret = handler.call(loadCtx, id, extraOptions);

      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) =>
          bindingifyLoadResult(args, ret, loadCtx, id, extraOptions.rawId),
        );
      }
      return bindingifyLoadResult(args, ret, loadCtx, id, extraOptions.rawId);
    },
    filter: bindingifyLoadFilter(options.filter),
  }));
}

function bindingifyLoadResult(
  args: BindingifyPluginArgs,
  ret: LoadResult,
  pluginContext: PluginContextImpl,
  id: string,
  rawId: string,
): BindingHookLoadOutput | undefined {
  if (ret == null) {
    return;
  }

  if (typeof ret === 'string') {
    return { code: ret };
  }

  recordModuleMeta(args, pluginContext, 'load', ret.meta);
  args.pluginContextData.updateModuleMeta(id, ret.meta || {});

  let map = preProcessSourceMap(ret, rawId);

  return {
    code: ret.code,
    map: bindingifySourcemap(map),
    moduleType: ret.moduleType,
    moduleSideEffects: ret.moduleSideEffects ?? undefined,
    declaredModuleSize: ret.declaredModuleSize,
  };
}

/**
 * `meta` lives only on the JavaScript side, so the persistent cache saves it with the result of
 * the module.
 */
function recordModuleMeta(
  args: BindingifyPluginArgs,
  pluginContext: PluginContextImpl,
  hookName: string,
  meta: CustomPluginOptions | null | undefined,
): void {
  // Checked before reading the native context, which may create it.
  if (!args.pluginContextData.persistentCache || meta == null) {
    return;
  }
  const context = pluginContext.nativeContext;
  const entries = args.pluginContextData.metaToSave(context, args.plugin.name, hookName, meta);
  if (entries) {
    context.recordModuleMeta(entries);
  }
}

function preProcessSourceMap(
  ret: SourceDescription,
  id: string,
): ExistingRawSourceMap | null | undefined {
  if (!ret.map) {
    return;
  }
  // Work on a copy, so the write to `sources` below does not change the plugin's object.
  let map =
    typeof ret.map === 'object'
      ? copySourcemapObject(ret.map)
      : (JSON.parse(ret.map) as ExistingRawSourceMap);
  if (map.sources?.length && map.sources[0] !== '') {
    // normalize original sourcemap sources
    // Port form https://github.com/rollup/rollup/blob/master/src/utils/collapseSourcemaps.ts#L180-L188.
    const directory = path.dirname(id) || '.';
    const sourceRoot = map.sourceRoot || '.';
    map.sources = map.sources.map((source) =>
      source == null ? null : path.resolve(directory, sourceRoot, source),
    );
  }
  return map;
}

export function bindingifyModuleParsed(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['moduleParsed']> {
  return bindingifyHook(args.plugin.moduleParsed, ({ handler }) => ({
    plugin: (ctx, moduleInfo) => {
      const pluginContext = createPluginContext(args, ctx);
      return discardResult(
        handler.call(
          pluginContext,
          transformModuleInfo(
            moduleInfo,
            args.pluginContextData.getModuleOption(moduleInfo.id),
            ctx,
            args.pluginContextData.moduleSideEffectsOption,
            (moduleId) =>
              args.pluginContextData.warnWriteAfterBuildEnd(moduleId, pluginContext.pluginName),
          ),
        ),
      );
    },
  }));
}
