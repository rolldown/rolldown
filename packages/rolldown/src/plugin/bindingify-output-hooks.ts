import type {
  BindingHookFilter,
  BindingHookRenderChunkOutput,
  BindingOutputs,
  BindingPluginContext,
  BindingPluginOptions,
  BindingResult,
  BindingRenderBundleEdit,
} from '../binding.cjs';
import { createMagicString, RolldownMagicString } from '../binding-magic-string';
import type { NormalizedOutputOptions } from '../options/normalized-output-options';
import { bindingifySourcemap } from '../types/sourcemap';
import type { NullValue } from '../types/utils';
import { aggregateBindingErrorsIntoJsError, unwrapBindingResult } from '../utils/error';
import { discardResult, isPromiseLike } from '../utils/misc';
import { transformRenderedChunk } from '../utils/transform-rendered-chunk';
import {
  type ChangedOutputs,
  collectChangedBundle,
  transformToOutputBundle,
} from '../utils/transform-to-rollup-output';
import { bindingifyRenderChunkFilter } from './bindingify-hook-filter';
import type { BindingifyPluginArgs } from './bindingify-plugin';
import { bindingifyHook, type PluginHookWithBindingExt } from './bindingify-plugin-hook-meta';
import type { FunctionPluginHooks, RenderedBundle, RenderedChunkMeta } from './index';
import { createPluginContext } from './plugin-context';

export function bindingifyRenderStart(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['renderStart']> {
  return bindingifyHook(args.plugin.renderStart, ({ handler }) => ({
    plugin: (ctx, opts) => {
      return discardResult(
        handler.call(
          createPluginContext(args, ctx),
          args.pluginContextData.getOutputOptions(opts),
          args.pluginContextData.getInputOptions(opts),
        ),
      );
    },
  }));
}

// Rolldown composes this map with the chunk's map and with the maps of later steps such as
// minification. A line-level map (`hires: false`, the default of `generateMap`) would make
// every token on a line resolve to that line's first mapping, so the default keeps the word
// boundaries. The `hires` option of the MagicString overrides it.
function generateSourcemap(
  magicString: RolldownMagicString,
  outputOptions: NormalizedOutputOptions,
) {
  if (!outputOptions.sourcemap) {
    return undefined;
  }
  const generatedMap = magicString.generateMap({ hires: magicString.hires ?? 'boundary' });
  return bindingifySourcemap({
    file: generatedMap.file,
    mappings: generatedMap.mappings,
    names: generatedMap.names,
    sources: generatedMap.sources,
    sourcesContent: generatedMap.sourcesContent.map((s) => s ?? null),
  });
}

const kRenderChunkMetaState: unique symbol = Symbol('__render_chunk_meta_state__');

interface RenderChunkMetaState {
  code: string;
  magicString: RolldownMagicString | undefined;
}

interface RenderChunkMetaCarrier {
  [kRenderChunkMetaState]?: RenderChunkMetaState;
}

const RENDER_CHUNK_MAGIC_STRING_DESC: PropertyDescriptor = {
  get(this: RenderChunkMetaCarrier): RolldownMagicString | undefined {
    const state = this?.[kRenderChunkMetaState];
    if (!state) return undefined;
    return (state.magicString ??= createMagicString(state.code));
  },
  configurable: true,
};

export function bindingifyRenderChunk(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['renderChunk'], BindingHookFilter | undefined> {
  return bindingifyHook(args.plugin.renderChunk, ({ handler, options }) => ({
    plugin: (ctx, code, chunk, opts, meta) => {
      // cache the chunks binding to deduplicated avoid clone chunks
      if (args.pluginContextData.getRenderChunkMeta() == null) {
        args.pluginContextData.setRenderChunkMeta({
          chunks: Object.fromEntries(
            Object.entries(meta.chunks).map(([key, value]) => [key, transformRenderedChunk(value)]),
          ),
        });
      }
      // Per-chunk calls of this hook run concurrently, so only the chunks map
      // is shared through the cache; each call gets its own meta object. A
      // getter defined on one shared object would be replaced by whichever
      // call started last, and a hook reading `meta.magicString` after an
      // `await` would get another chunk's code.
      const renderChunkMeta: RenderedChunkMeta = {
        chunks: args.pluginContextData.getRenderChunkMeta()!.chunks,
      };

      const state: RenderChunkMetaState = { code, magicString: undefined };
      Object.defineProperty(renderChunkMeta, kRenderChunkMetaState, {
        value: state,
        configurable: true,
      });
      Object.defineProperty(renderChunkMeta, 'magicString', RENDER_CHUNK_MAGIC_STRING_DESC);

      const outputOptions = args.pluginContextData.getOutputOptions(opts);
      const ret = handler.call(
        createPluginContext(args, ctx),
        code,
        transformRenderedChunk(chunk),
        outputOptions,
        renderChunkMeta,
      );

      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) => bindingifyRenderChunkResult(ret, outputOptions));
      }
      return bindingifyRenderChunkResult(ret, outputOptions);
    },
    filter: bindingifyRenderChunkFilter(options.filter),
  }));
}

function bindingifyRenderChunkResult(
  ret: Awaited<ReturnType<FunctionPluginHooks['renderChunk']>>,
  outputOptions: NormalizedOutputOptions,
): BindingHookRenderChunkOutput | undefined {
  return ret == null ? undefined : bindingifyRenderedCode(ret, outputOptions);
}

function bindingifyRenderedCode(
  ret: Exclude<ReturnType<FunctionPluginHooks['renderChunk']>, NullValue>,
  outputOptions: NormalizedOutputOptions,
): BindingHookRenderChunkOutput {
  // Handle MagicString return value directly
  if (ret instanceof RolldownMagicString) {
    return { code: ret.toString(), map: generateSourcemap(ret, outputOptions) };
  }

  if (typeof ret === 'string') {
    return { code: ret };
  }

  // Handle object return with code as MagicString
  if (ret.code instanceof RolldownMagicString) {
    const magicString = ret.code as RolldownMagicString;
    const normalizedCode = magicString.toString();
    // If map is explicitly null, don't generate sourcemap (opt-out)
    // If map is undefined, auto-generate from MagicString
    if (ret.map === null) {
      return { code: normalizedCode, map: null };
    }
    if (ret.map === undefined) {
      return { code: normalizedCode, map: generateSourcemap(magicString, outputOptions) };
    }
    return {
      code: normalizedCode,
      map: bindingifySourcemap(ret.map),
    };
  }

  if (ret.map === null) {
    return { code: ret.code, map: null };
  }

  return {
    code: ret.code,
    map: bindingifySourcemap(ret.map),
  };
}

export function bindingifyRenderBundle(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['renderBundle']> {
  return bindingifyHook(args.plugin.renderBundle, ({ handler }) => ({
    plugin: (ctx, opts, chunks) => {
      const outputOptions = args.pluginContextData.getOutputOptions(opts);
      const bundle: RenderedBundle = Object.fromEntries(
        chunks.map((bindingChunk) => {
          const chunk = transformRenderedChunk(bindingChunk.chunk);
          let code: string;
          let hasCode = false;
          Object.defineProperty(chunk, 'code', {
            enumerable: true,
            configurable: true,
            get() {
              if (!hasCode) {
                code = bindingChunk.takeCode();
                hasCode = true;
              }
              return code;
            },
            set(value: string) {
              code = value;
              hasCode = true;
            },
          });
          return [chunk.fileName, chunk as RenderedBundle[string]] as const;
        }),
      );
      const ret = handler.call(createPluginContext(args, ctx), outputOptions, bundle);
      const bindingifyEdits = (
        edits: Awaited<ReturnType<FunctionPluginHooks['renderBundle']>>,
      ): BindingRenderBundleEdit[] | undefined =>
        edits == null
          ? undefined
          : Array.from(edits, ([fileName, output]) => ({
              fileName,
              output: bindingifyRenderedCode(output, outputOptions),
            }));
      return isPromiseLike(ret) ? Promise.resolve(ret).then(bindingifyEdits) : bindingifyEdits(ret);
    },
  }));
}

export function bindingifyAugmentChunkHash(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['augmentChunkHash']> {
  return bindingifyHook(args.plugin.augmentChunkHash, ({ handler }) => ({
    plugin: (ctx, chunk) => {
      return handler.call(createPluginContext(args, ctx), transformRenderedChunk(chunk));
    },
  }));
}

export function bindingifyResolveFileUrl(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['resolveFileUrl']> {
  return bindingifyHook(args.plugin.resolveFileUrl, ({ handler }) => ({
    plugin: (ctx, resolveFileUrlArgs) => {
      return handler.call(createPluginContext(args, ctx), resolveFileUrlArgs);
    },
  }));
}

export function bindingifyRenderError(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['renderError']> {
  return bindingifyHook(args.plugin.renderError, ({ handler }) => ({
    plugin: (ctx, err) => {
      return discardResult(
        handler.call(createPluginContext(args, ctx), aggregateBindingErrorsIntoJsError(err)),
      );
    },
  }));
}

function createOutputBundle(
  args: BindingifyPluginArgs,
  ctx: BindingPluginContext,
  bundle: BindingResult<BindingOutputs>,
) {
  const changed: ChangedOutputs = {
    updated: new Map(),
    deleted: new Set(),
  };
  const context = createPluginContext(args, ctx);
  const output = transformToOutputBundle(
    context,
    unwrapBindingResult(bundle),
    changed,
    args.pluginContextData.outputCodeCache,
  );
  return { changed, context, output };
}

export function bindingifyGenerateBundle(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['generateBundle']> {
  return bindingifyHook(args.plugin.generateBundle, ({ handler }) => ({
    plugin: (ctx, bundle, isWrite, opts) => {
      const { changed, context, output } = createOutputBundle(args, ctx, bundle);
      const result = handler.call(
        context,
        args.pluginContextData.getOutputOptions(opts),
        output,
        isWrite,
      );
      if (isPromiseLike(result)) {
        return Promise.resolve(result).then(() => collectChangedBundle(changed, output));
      }
      return collectChangedBundle(changed, output);
    },
  }));
}

export function bindingifyWriteBundle(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['writeBundle']> {
  return bindingifyHook(args.plugin.writeBundle, ({ handler }) => ({
    plugin: (ctx, bundle, opts) => {
      const { changed, context, output } = createOutputBundle(args, ctx, bundle);
      const result = handler.call(context, args.pluginContextData.getOutputOptions(opts), output);
      if (isPromiseLike(result)) {
        return Promise.resolve(result).then(() => collectChangedBundle(changed, output));
      }
      return collectChangedBundle(changed, output);
    },
  }));
}

export function bindingifyCloseBundle(
  args: BindingifyPluginArgs,
): PluginHookWithBindingExt<BindingPluginOptions['closeBundle']> {
  return bindingifyHook(args.plugin.closeBundle, ({ handler }) => ({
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

export function bindingifyAddonHook<K extends 'banner' | 'footer' | 'intro' | 'outro'>(
  args: BindingifyPluginArgs,
  name: K,
): PluginHookWithBindingExt<BindingPluginOptions[K]> {
  return bindingifyHook(args.plugin[name], ({ handler }) => ({
    plugin: (ctx, chunk) => {
      if (typeof handler === 'string') {
        return handler;
      }

      return handler.call(createPluginContext(args, ctx), transformRenderedChunk(chunk));
    },
  }));
}
