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

      // Add lazy-loaded magicString. Clear `chunkCode` once instantiated so retaining
      // `meta` does not pin both the JS string and the native wrapper.
      let chunkCode: string | undefined = code;
      let magicStringInstance: RolldownMagicString | undefined;
      Object.defineProperty(renderChunkMeta, 'magicString', {
        get() {
          if (magicStringInstance) {
            return magicStringInstance;
          }
          if (chunkCode !== undefined) {
            magicStringInstance = createMagicString(chunkCode);
            chunkCode = undefined;
          }
          return magicStringInstance;
        },
        configurable: true,
      });

      const outputOptions = args.pluginContextData.getOutputOptions(opts);
      const ret = handler.call(
        createPluginContext(args, ctx),
        code,
        transformRenderedChunk(chunk),
        outputOptions,
        renderChunkMeta,
      );

      if (isPromiseLike(ret)) {
        return Promise.resolve(ret).then((ret) => bindingifyRenderChunkResult(ret));
      }
      return bindingifyRenderChunkResult(ret);
    },
    filter: bindingifyRenderChunkFilter(options.filter),
  }));
}

function bindingifyRenderChunkResult(
  ret: Awaited<ReturnType<FunctionPluginHooks['renderChunk']>>,
): BindingHookRenderChunkOutput | undefined {
  return ret == null ? undefined : bindingifyRenderedCode(ret);
}

function bindingifyRenderedCode(
  ret: Exclude<ReturnType<FunctionPluginHooks['renderChunk']>, NullValue>,
): BindingHookRenderChunkOutput {
  // Pass native MagicString instances directly to Rust so code and sourcemap
  // generation run off the JS thread and native buffers are released immediately.
  if (ret instanceof RolldownMagicString) {
    return { code: ret };
  }

  if (typeof ret === 'string') {
    return { code: ret };
  }

  // Handle object return `{ code, map? }` for both plain strings and native MagicString
  // instances. If `map` is explicitly `null`, opt out of sourcemap generation; if `map` is
  // `undefined` and `code` is a native MagicString, Rust auto-generates the map when
  // sourcemaps are enabled.
  if (ret.map === null) {
    return { code: ret.code, map: null };
  }
  if (ret.map === undefined) {
    return { code: ret.code };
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
              output: bindingifyRenderedCode(output),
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
