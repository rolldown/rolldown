import type { BindingChunkingContext, BindingOutputOptions } from '../binding.cjs';
import type { LogHandler } from '../log/log-handler';
import {
  logDeprecation,
  logIgnoredOption,
  logMissingCodeSplittingGroupDebugName,
} from '../log/logs';
import { LOG_LEVEL_WARN } from '../log/logging';
import type {
  CodeSplittingGroup,
  CodeSplittingNameFunction,
  CodeSplittingOptions,
  CodeSplittingTestFunction,
  OutputOptions,
} from '../options/output-options';
import type { PluginContextData } from '../plugin/plugin-context-data';
import { ChunkingContextImpl } from '../types/chunking-context';
import { transformAssetSource } from './asset-source';
import { arraify, unimplemented } from './misc';
import { transformOutputHookChunk } from './transform-rendered-chunk';
import {
  measureHookCost,
  measureIfFunction,
  OUTPUT_OPTIONS_OWNER,
  type PluginTimingsRecorder,
} from './plugin-timings';

export function bindingifyOutputOptions(
  outputOptions: OutputOptions,
  pluginContextData: PluginContextData,
  onLog: LogHandler,
  timings: PluginTimingsRecorder | undefined,
): BindingOutputOptions {
  const {
    dir,
    charset,
    format,
    exports,
    hashCharacters,
    sourcemap,
    sourcemapBaseUrl,
    sourcemapDebugIds,
    sourcemapFileNames,
    sourcemapExcludeSources,
    sourcemapIgnoreList,
    sourcemapPathTransform,
    name,
    assetFileNames,
    entryFileNames,
    chunkFileNames,
    banner,
    footer,
    postBanner,
    postFooter,
    intro,
    outro,
    esModule,
    globals,
    paths,
    generatedCode,
    file,
    // Already measured at the source; see `createBundlerOptions`.
    sanitizeFileName,
    preserveModules,
    virtualDirname,
    legalComments,
    comments,
    preserveModulesRoot,
    manualChunks,
    topLevelVar,
    cleanDir,
    strictExecutionOrder,
  } = outputOptions;

  const codeSplitting = outputOptions.codeSplitting;
  const hasDeprecatedInlineChunks =
    codeSplitting != null &&
    typeof codeSplitting === 'object' &&
    'experimentalInlineCommonChunks' in codeSplitting;

  if (legalComments != null) {
    onLog(
      LOG_LEVEL_WARN,
      logDeprecation('`legalComments` option is deprecated, please use `comments.legal` instead.'),
    );
  }

  // Handle codeSplitting and inlineDynamicImports
  const { inlineDynamicImports, advancedChunks } = bindingifyCodeSplitting(
    codeSplitting,
    outputOptions.inlineDynamicImports,
    outputOptions.advancedChunks,
    manualChunks,
    pluginContextData,
    onLog,
    timings,
    hasDeprecatedInlineChunks,
  );

  return {
    dir,
    charset,
    // Handle case: rollup/test/sourcemaps/samples/sourcemap-file-hashed/_config.js
    file: file == null ? undefined : file,
    format: bindingifyFormat(format),
    exports,
    hashCharacters,
    sourcemap: bindingifySourcemap(sourcemap),
    sourcemapBaseUrl,
    sourcemapDebugIds,
    sourcemapFileNames: measureIfFunction(
      timings,
      OUTPUT_OPTIONS_OWNER,
      'sourcemapFileNames',
      sourcemapFileNames,
    ),
    sourcemapExcludeSources,
    sourcemapIgnoreList: batchSourcemapIgnoreList(
      measureIfFunction(
        timings,
        OUTPUT_OPTIONS_OWNER,
        'sourcemapIgnoreList',
        sourcemapIgnoreList ?? /node_modules/,
      ),
    ),
    sourcemapPathTransform: batchSourcemapPathTransform(
      measureIfFunction(
        timings,
        OUTPUT_OPTIONS_OWNER,
        'sourcemapPathTransform',
        sourcemapPathTransform,
      ),
    ),
    banner: bindingifyAddon(banner, 'banner', timings),
    footer: bindingifyAddon(footer, 'footer', timings),
    postBanner: bindingifyAddon(postBanner, 'postBanner', timings),
    postFooter: bindingifyAddon(postFooter, 'postFooter', timings),
    intro: bindingifyAddon(intro, 'intro', timings),
    outro: bindingifyAddon(outro, 'outro', timings),
    extend: outputOptions.extend,
    globals: measureIfFunction(timings, OUTPUT_OPTIONS_OWNER, 'globals', globals),
    paths: measureIfFunction(timings, OUTPUT_OPTIONS_OWNER, 'paths', paths),
    generatedCode,
    esModule,
    name,
    // Already measured at the source; see `createBundlerOptions`.
    assetFileNames: bindingifyAssetFilenames(assetFileNames),
    entryFileNames: measureIfFunction(
      timings,
      OUTPUT_OPTIONS_OWNER,
      'entryFileNames',
      entryFileNames,
    ),
    chunkFileNames: measureIfFunction(
      timings,
      OUTPUT_OPTIONS_OWNER,
      'chunkFileNames',
      chunkFileNames,
    ),
    plugins: [],
    minify: outputOptions.minify,
    externalLiveBindings: outputOptions.externalLiveBindings,
    inlineDynamicImports,
    dynamicImportInCjs: outputOptions.dynamicImportInCjs,
    manualCodeSplitting: advancedChunks,
    polyfillRequire: outputOptions.polyfillRequire,
    sanitizeFileName,
    preserveModules,
    virtualDirname,
    legalComments,
    comments: bindingifyComments(comments),
    preserveModulesRoot,
    topLevelVar,
    minifyInternalExports: outputOptions.minifyInternalExports,
    cleanDir,
    strictExecutionOrder,
    strict: outputOptions.strict,
  };
}

type AddonKeys = 'banner' | 'footer' | 'intro' | 'outro';

function bindingifyAddon(
  configAddon: OutputOptions[AddonKeys],
  name: AddonKeys | 'postBanner' | 'postFooter',
  timings: PluginTimingsRecorder | undefined,
): BindingOutputOptions[AddonKeys] {
  if (configAddon == null || configAddon === '') {
    return undefined;
  }
  if (typeof configAddon === 'function') {
    // Measure the user's callback, not `transformOutputHookChunk` around it, so the row is
    // their work rather than the conversion their choice of a function forced.
    const measured = measureHookCost(timings, OUTPUT_OPTIONS_OWNER, name, configAddon);
    return async (chunk) => measured(transformOutputHookChunk(chunk));
  }
  return configAddon;
}

function bindingifyFormat(format: OutputOptions['format']): BindingOutputOptions['format'] {
  switch (format) {
    case undefined:
    case 'es':
    case 'esm':
    case 'module': {
      return 'es';
    }
    case 'cjs':
    case 'commonjs': {
      return 'cjs';
    }
    case 'iife': {
      return 'iife';
    }
    case 'umd': {
      return 'umd';
    }
    default:
      unimplemented(`output.format: ${format}`);
  }
}

function bindingifySourcemap(
  sourcemap: OutputOptions['sourcemap'],
): BindingOutputOptions['sourcemap'] {
  switch (sourcemap) {
    case true:
      return 'file';
    case 'inline':
      return 'inline';
    case false:
    case undefined:
      return undefined;
    case 'hidden':
      return 'hidden';
    default:
      throw new Error(`unknown sourcemap: ${sourcemap}`);
  }
}

function bindingifyAssetFilenames(
  assetFileNames: OutputOptions['assetFileNames'],
): BindingOutputOptions['assetFileNames'] {
  if (typeof assetFileNames === 'function') {
    return (asset) => {
      return assetFileNames({
        name: asset.name,
        names: asset.names,
        originalFileName: asset.originalFileName,
        originalFileNames: asset.originalFileNames,
        source: transformAssetSource(asset.source),
        type: 'asset',
      });
    };
  }
  return assetFileNames;
}

function bindingifyComments(comments: OutputOptions['comments']): BindingOutputOptions['comments'] {
  if (comments == null) {
    return undefined;
  }
  if (typeof comments === 'boolean') {
    return comments;
  }
  return comments;
}

function validateManualChunks(manualChunks: unknown): void {
  if (typeof manualChunks === 'function') {
    return;
  }
  if (Object.prototype.toString.call(manualChunks) === '[object Object]') {
    throw new Error(
      'Invalid value for "output.manualChunks": the object form is not supported. Use "output.codeSplitting.groups" instead. See https://rolldown.rs/in-depth/manual-code-splitting',
    );
  }
  const received = Array.isArray(manualChunks) ? 'array' : typeof manualChunks;
  throw new Error(
    `Invalid value for "output.manualChunks": expected a function, received ${received}.`,
  );
}

function bindingifyCodeSplitting(
  codeSplitting: OutputOptions['codeSplitting'],
  inlineDynamicImportsOption: OutputOptions['inlineDynamicImports'],
  advancedChunks: OutputOptions['advancedChunks'],
  manualChunks: OutputOptions['manualChunks'],
  pluginContextData: PluginContextData,
  onLog: LogHandler,
  timings: PluginTimingsRecorder | undefined,
  hasDeprecatedInlineChunks: boolean,
): {
  inlineDynamicImports: BindingOutputOptions['inlineDynamicImports'];
  advancedChunks: BindingOutputOptions['manualCodeSplitting'];
} {
  let inlineDynamicImports: boolean | undefined;
  let effectiveChunksOption: CodeSplittingOptions | undefined;
  let migratedManualChunksGroup: CodeSplittingGroup | undefined;
  // Rows name the option the user actually wrote, not the one they were migrated into.
  let chunksOptionName: 'codeSplitting' | 'advancedChunks' | 'manualChunks' = 'codeSplitting';

  // Handle codeSplitting boolean values
  if (codeSplitting === false) {
    // Warn if inlineDynamicImports is also set
    if (inlineDynamicImportsOption != null) {
      onLog(
        LOG_LEVEL_WARN,
        logIgnoredOption('inlineDynamicImports', '`codeSplitting: false` is set'),
      );
    }
    // Validate that manualChunks is not set with code splitting disabled
    if (manualChunks != null) {
      throw new Error(
        'Invalid configuration: "output.manualChunks" cannot be used when "output.codeSplitting" is set to false.',
      );
    }
    // When code splitting is disabled, ignore advancedChunks
    if (advancedChunks != null) {
      onLog(
        LOG_LEVEL_WARN,
        logIgnoredOption('advancedChunks', '`codeSplitting` is set to `false`'),
      );
    }
    // Return early - no advanced chunks when code splitting is disabled
    return {
      inlineDynamicImports: true,
      advancedChunks: undefined,
    };
  } else if (codeSplitting === true) {
    // Explicit code splitting enabled - ignore deprecated inlineDynamicImports
    if (inlineDynamicImportsOption != null) {
      onLog(
        LOG_LEVEL_WARN,
        logIgnoredOption('inlineDynamicImports', '`codeSplitting: true` is set'),
      );
    }
  } else if (codeSplitting == null) {
    // Default behavior: no inlining, automatic code splitting
    // Check if deprecated inlineDynamicImports is used
    if (inlineDynamicImportsOption != null) {
      onLog(
        LOG_LEVEL_WARN,
        logDeprecation(
          '`inlineDynamicImports` option is deprecated, please use `codeSplitting: false` instead.',
        ),
      );
      inlineDynamicImports = inlineDynamicImportsOption;
    }
  } else {
    // codeSplitting is an object (advanced config)
    effectiveChunksOption = codeSplitting;
    chunksOptionName = 'codeSplitting';
    // Ignore inlineDynamicImports if codeSplitting object is specified
    if (inlineDynamicImportsOption != null) {
      onLog(
        LOG_LEVEL_WARN,
        logIgnoredOption('inlineDynamicImports', 'the `codeSplitting` option is specified'),
      );
    }
  }

  // Validate inlineDynamicImports conflicts with manualChunks
  if (inlineDynamicImports === true && manualChunks != null) {
    throw new Error(
      'Invalid value "true" for option "output.inlineDynamicImports" - this option is not supported for "output.manualChunks".',
    );
  }

  // Handle advancedChunks deprecation (only if codeSplitting is not set to object)
  if (effectiveChunksOption == null) {
    if (advancedChunks != null) {
      onLog(
        LOG_LEVEL_WARN,
        logDeprecation(
          '`advancedChunks` option is deprecated, please use `codeSplitting` instead.',
        ),
      );
      effectiveChunksOption = advancedChunks;
      chunksOptionName = 'advancedChunks';
    }
  } else if (advancedChunks != null) {
    onLog(
      LOG_LEVEL_WARN,
      logIgnoredOption('advancedChunks', 'the `codeSplitting` option is specified'),
    );
  }

  // Handle manualChunks migration
  if (manualChunks != null && effectiveChunksOption != null) {
    onLog(
      LOG_LEVEL_WARN,
      logIgnoredOption('manualChunks', 'the `codeSplitting` option is specified'),
    );
  } else if (manualChunks != null) {
    validateManualChunks(manualChunks);
    chunksOptionName = 'manualChunks';
    migratedManualChunksGroup = {
      name(moduleId, ctx) {
        return manualChunks(moduleId, {
          getModuleInfo: (id) => ctx.getModuleInfo(id),
        });
      },
    };
    effectiveChunksOption = {
      groups: [migratedManualChunksGroup],
    };
  }

  // `inlineDynamicImports: true` (the deprecated alias for `codeSplitting: false`) disables code
  // splitting, so any resolved chunk grouping is dropped here, mirroring the `codeSplitting: false`
  // path above. `manualChunks` already throws earlier, so only `advancedChunks` can reach this
  // point. Without this, the grouping would be forwarded and then silently discarded in the Rust
  // binding, ignoring the requested groups without any diagnostic.
  if (inlineDynamicImports === true && effectiveChunksOption != null) {
    onLog(
      LOG_LEVEL_WARN,
      logIgnoredOption('advancedChunks', '`inlineDynamicImports: true` disables code splitting'),
    );
    effectiveChunksOption = undefined;
  }

  // Transform effectiveChunksOption to binding format
  let advancedChunksResult: BindingOutputOptions['manualCodeSplitting'];
  if (effectiveChunksOption != null) {
    const options = effectiveChunksOption;
    const { groups } = options;
    let inlineChunks =
      chunksOptionName === 'advancedChunks'
        ? options.experimentalInlineCommonChunks
        : options.inlineChunks;
    if (hasDeprecatedInlineChunks) {
      if (inlineChunks === undefined) {
        onLog(
          LOG_LEVEL_WARN,
          logDeprecation(
            '`output.codeSplitting.experimentalInlineCommonChunks` is deprecated. Use `output.codeSplitting.inlineChunks`.',
          ),
        );
        inlineChunks = options.experimentalInlineCommonChunks;
      } else {
        onLog(
          LOG_LEVEL_WARN,
          logIgnoredOption(
            'output.codeSplitting.experimentalInlineCommonChunks',
            '`output.codeSplitting.inlineChunks` is set',
          ),
        );
      }
    }
    // Filter the inlining keys before reading the remaining values.
    const restOptions = Object.fromEntries(
      Object.keys(options)
        .filter(
          (key) =>
            key !== 'groups' && key !== 'inlineChunks' && key !== 'experimentalInlineCommonChunks',
        )
        .map((key) => [key, options[key as keyof typeof options]]),
    );
    let chunkingContext: ChunkingContextImpl | undefined;
    const getChunkingContext = (bindingContext: BindingChunkingContext) =>
      (chunkingContext ??= new ChunkingContextImpl(bindingContext, pluginContextData));
    advancedChunksResult = {
      ...restOptions,
      experimentalInlineCommonChunks:
        inlineChunks == null
          ? undefined
          : {
              maxSize: inlineChunks.maxSize,
              maxDuplicatedSize: inlineChunks.maxDuplicatedSize,
              exclude:
                inlineChunks.exclude == null
                  ? undefined
                  : arraify(inlineChunks.exclude).map((matcher) =>
                      typeof matcher === 'function'
                        ? batchTest(
                            measureHookCost(
                              timings,
                              OUTPUT_OPTIONS_OWNER,
                              'codeSplitting.inlineChunks.exclude',
                              matcher,
                            ),
                            'output.codeSplitting.inlineChunks.exclude',
                          )
                        : matcher,
                    ),
            },
      internalInvalidateModuleInfoCache: () => {
        chunkingContext?.clearModuleInfoCache();
        chunkingContext = undefined;
      },
      groups: groups?.map((group, index) => {
        const { debugName, name, test, ...restGroup } = group;
        // The group object supplies a stable key across repeated outputs.
        // Different group objects remain separate when their labels match.
        // The migration creates a new group for each output. The original `manualChunks`
        // callback keeps one timing row across repeated outputs.
        const timingKey = group === migratedManualChunksGroup ? (manualChunks ?? group) : group;
        const timingOwner =
          timings === undefined
            ? OUTPUT_OPTIONS_OWNER
            : { ...OUTPUT_OPTIONS_OWNER, key: timingKey };
        // Each group gets its own row, so the rows have to be tellable apart. The position
        // identifies the group in the config, and a label makes that position easier to read.
        const groupName = `${chunksOptionName} groups[${index}]`;
        let testTimingName = `${groupName}.test`;
        let nameTimingName = `${groupName}.name`;
        if (timings !== undefined) {
          if (chunksOptionName === 'manualChunks') {
            nameTimingName = 'manualChunks';
          } else {
            const label = debugName ?? (typeof name === 'string' ? name : undefined);
            if (label === undefined) {
              if (typeof name === 'function' && !timings.warnedMissingGroupLabels.has(timingKey)) {
                timings.warnedMissingGroupLabels.add(timingKey);
                onLog(
                  LOG_LEVEL_WARN,
                  logMissingCodeSplittingGroupDebugName(
                    `output.${chunksOptionName}.groups[${index}]`,
                  ),
                );
              }
            } else {
              const labelSuffix = ` ${JSON.stringify(label)}`;
              testTimingName = `${groupName}.test${labelSuffix}`;
              nameTimingName = `${groupName}.name${labelSuffix}`;
            }
          }
        }
        return {
          ...restGroup,
          test:
            typeof test === 'function'
              ? batchTest(measureHookCost(timings, timingOwner, testTimingName, test))
              : test,
          // The core calls this classifier directly rather than through a plugin, so it
          // belongs to no plugin's rows — and it runs once per module, which is how it ends
          // up dominating a build.
          name:
            typeof name === 'function'
              ? batchName(
                  measureHookCost(timings, timingOwner, nameTimingName, name),
                  getChunkingContext,
                )
              : name,
        };
      }),
    };
  }

  return {
    inlineDynamicImports,
    advancedChunks: advancedChunksResult,
  };
}

/**
 * Wraps a per-id `test` in the batched shim that the binding expects.
 *
 * The loop runs in JS so that a group makes one napi crossing, not one per module.
 *
 * The result is a `Uint8Array`, which crosses as a buffer instead of one tagged value per id.
 */
function batchTest(
  test: CodeSplittingTestFunction,
  optionName = 'output.codeSplitting.groups[].test',
): (ids: string[]) => Uint8Array {
  return (ids) => {
    const results = new Uint8Array(ids.length);
    for (let index = 0; index < ids.length; index++) {
      const result = test(ids[index]);
      // napi reports the type of the array, not of the bad element, so the check runs here.
      if (result != null && typeof result !== 'boolean') {
        throw new TypeError(
          `\`${optionName}\` returned ${typeof result} for module "${
            ids[index]
          }", but expected a boolean, null or undefined.`,
        );
      }
      results[index] = result === true ? 1 : 0;
    }
    return results;
  };
}

/**
 * This is the `name` equivalent of {@linkcode batchTest}. All groups in a chunking pass share
 * a context so repeated module queries reuse their JavaScript values.
 */
function batchName(
  name: CodeSplittingNameFunction,
  getChunkingContext: (bindingContext: BindingChunkingContext) => ChunkingContextImpl,
): (
  ids: string[],
  bindingContext: BindingChunkingContext,
) => ReturnType<CodeSplittingNameFunction>[] {
  return (ids, bindingContext) => {
    const context = getChunkingContext(bindingContext);
    const results: ReturnType<CodeSplittingNameFunction>[] = [];
    for (let index = 0; index < ids.length; index++) {
      const result = name(ids[index], context);
      // napi reports the type of the array, not of the bad element, so the check runs here.
      if (result != null && typeof result !== 'string') {
        throw new TypeError(
          `\`output.codeSplitting.groups[].name\` returned ${typeof result} for module "${
            ids[index]
          }", but expected a string, null or undefined.`,
        );
      }
      results.push(result);
    }
    return results;
  };
}

/**
 * Wraps a per-source `sourcemapIgnoreList` in the batched shim that the binding expects.
 *
 * The loop runs in JS so that a sourcemap makes one napi crossing, not one per source. The old
 * Rust loop also awaited each call before it started the next.
 *
 * The result is a `Uint8Array`, which crosses as a buffer instead of one tagged value per source.
 *
 * A boolean, string or regular expression passes through. Rust reads those without a call.
 */
function batchSourcemapIgnoreList(
  ignoreList: OutputOptions['sourcemapIgnoreList'],
): BindingOutputOptions['sourcemapIgnoreList'] {
  if (typeof ignoreList !== 'function') {
    return ignoreList;
  }
  return (sources, sourcemapPath) => {
    const results = new Uint8Array(sources.length);
    for (let index = 0; index < sources.length; index++) {
      const result = ignoreList(sources[index], sourcemapPath);
      // napi reports the type of the array, not of the bad element, so the check runs here.
      if (typeof result !== 'boolean') {
        throw new TypeError(
          `\`output.sourcemapIgnoreList\` returned ${typeof result} for source "${
            sources[index]
          }", but expected a boolean.`,
        );
      }
      results[index] = result ? 1 : 0;
    }
    return results;
  };
}

/**
 * The `sourcemapPathTransform` counterpart of {@linkcode batchSourcemapIgnoreList}.
 *
 * A path cannot be reduced to a byte, so this batch is still an array of strings. napi reports the
 * type of the array, not of the bad element, so the check runs here.
 */
function batchSourcemapPathTransform(
  pathTransform: OutputOptions['sourcemapPathTransform'],
): BindingOutputOptions['sourcemapPathTransform'] {
  if (typeof pathTransform !== 'function') {
    return pathTransform;
  }
  return (sources, sourcemapPath) => {
    const results: string[] = [];
    for (let index = 0; index < sources.length; index++) {
      const result = pathTransform(sources[index], sourcemapPath);
      if (typeof result !== 'string') {
        throw new TypeError(
          `\`output.sourcemapPathTransform\` returned ${typeof result} for source "${
            sources[index]
          }", but expected a string.`,
        );
      }
      results.push(result);
    }
    return results;
  };
}
