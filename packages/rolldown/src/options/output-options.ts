import type {
  CodegenOptions as BindingCodegenOptions,
  ManglePropertiesOptions as BindingManglePropertiesOptions,
  MinifyOptions as BindingMinifyOptions,
  PreRenderedChunk,
} from '../binding.cjs';
import type { RolldownOutputPluginOption } from '../plugin';
import type { SourcemapIgnoreListOption, SourcemapPathTransformOption } from '../types/misc';
import type { ModuleInfo } from '../types/module-info';
import type { RenderedChunk } from '../types/rolldown-output';
import type { NullValue, StringOrRegExp } from '../types/utils';
import type { AssetSource } from '../utils/asset-source';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { InputOptions } from './input-options';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { InternalModuleFormat } from './normalized-output-options';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { Plugin } from '../plugin';

export type GeneratedCodePreset = 'es5' | 'es2015';

export interface GeneratedCodeOptions {
  /**
   * Whether to use `Symbol.toStringTag` for namespace objects.
   * @default `true` with the `'es2015'` preset and `false` with the `'es5'` preset
   */
  symbols?: boolean;
  /**
   * Allows choosing one of the presets listed above while overriding some options.
   *
   * ```js
   * export default {
   *   output: {
   *     generatedCode: {
   *       preset: 'es2015',
   *       symbols: false
   *     }
   *   }
   * };
   * ```
   *
   * @default 'es2015'
   */
  preset?: GeneratedCodePreset;
  /**
   * Whether to add readable names to internal variables for profiling purposes.
   *
   * When enabled, generated code will use descriptive variable names that correspond
   * to the original module names, making it easier to profile and debug the bundled code.
   *
   * @default false
   *
   * {@include ./docs/output-generated-code-profiler-names.md}
   */
  profilerNames?: boolean;
}

/** @inline */
export type ModuleFormat = 'es' | 'cjs' | 'esm' | 'module' | 'commonjs' | 'iife' | 'umd';

/** @inline */
export type AddonFunction = (chunk: RenderedChunk) => string | Promise<string>;

/** @inline */
export type ChunkFileNamesFunction = (chunkInfo: PreRenderedChunk) => string;

/** @inline */
export type SanitizeFileNameFunction = (name: string) => string;

/** @category Plugin APIs */
export interface PreRenderedAsset {
  type: 'asset';
  /** @deprecated Use {@linkcode names} instead. */
  name?: string;
  names: string[];
  /** @deprecated Use {@linkcode originalFileNames} instead. */
  originalFileName?: string;
  /** The list of the absolute paths to the original file of this asset. */
  originalFileNames: string[];
  /** The content of this asset. */
  source: AssetSource;
}

/** @inline */
export type AssetFileNamesFunction = (chunkInfo: PreRenderedAsset) => string;

/** @inline */
export type PathsFunction = (id: string) => string;

/** @inline */
export type ManualChunksFunction = (
  moduleId: string,
  meta: { getModuleInfo: (moduleId: string) => ModuleInfo | null },
) => string | NullValue;

/** @inline */
export type GlobalsFunction = (name: string) => string;

/** @category Code Splitting */
export type CodeSplittingNameFunction = (
  moduleId: string,
  ctx: ChunkingContext,
) => string | NullValue;

/** @inline @category Code Splitting */
export type CodeSplittingTestFunction = (id: string) => boolean | undefined | void;

/** @since 1.2.6 */
export interface ManglePropertiesOptions extends Omit<BindingManglePropertiesOptions, 'cache'> {
  /**
   * Stable mappings from original names to output names. `false` reserves an original name.
   * String targets must be valid identifiers and cannot be `__proto__`, `constructor`, or
   * `prototype`. Generated mappings are returned as `RolldownOutput.mangleCache`.
   */
  cache?: Record<string, string | false>;
}

export type MinifyCodegenOptions = Omit<BindingCodegenOptions, 'comments'>;

export type MinifyOptions = Omit<
  BindingMinifyOptions,
  'module' | 'sourcemap' | 'mangleProps' | 'codegen'
> & {
  codegen?: boolean | MinifyCodegenOptions;
  /**
   * Mangle matching property names. This currently requires a single JavaScript output chunk.
   * Rolldown throws an error when this option is used with multiple JavaScript chunks.
   *
   * Reserve names accessed indirectly, through module namespace objects, or by code outside
   * Rolldown's minification.
   * Numeric spellings, `__proto__`, `constructor`, and `prototype` are never mangled.
   *
   * @since 1.2.6
   */
  mangleProps?: ManglePropertiesOptions;
};

export interface CommentsOptions {
  /**
   * Comments that contain `@license`, `@preserve` or start with `//!` or `/*!`
   */
  legal?: boolean;
  /**
   * Comments that contain `@__PURE__`, `@__NO_SIDE_EFFECTS__` or `@vite-ignore`
   */
  annotation?: boolean;
  /**
   * JSDoc comments
   */
  jsdoc?: boolean;
}

/** @inline @category Code Splitting */
export interface ChunkingContext {
  /**
   * The returned object and its dependency arrays are reused within the current chunking pass.
   * Treat graph fields as read-only. `meta` properties and the `moduleSideEffects` field remain mutable.
   */
  getModuleInfo(moduleId: string): ModuleInfo | null;
}

export interface OutputOptions {
  /**
   * The directory in which all generated chunks are placed.
   *
   * The {@linkcode file | output.file} option can be used instead if only a single chunk is generated.
   *
   * {@include ./docs/output-dir.md}
   *
   * @default 'dist'
   */
  dir?: string;
  /**
   * The file path for the single generated chunk.
   *
   * The {@linkcode dir | output.dir} option should be used instead if multiple chunks are generated.
   */
  file?: string;
  /**
   * Controls how non-ASCII characters are represented in generated JavaScript.
   *
   * - `'utf8'`: Preserve non-ASCII characters.
   * - `'ascii'`: Escape non-ASCII characters where possible.
   *
   * {@include ./docs/output-charset.md}
   *
   * @default 'utf8'
   * @since 1.2.14
   */
  charset?: 'ascii' | 'utf8';
  /**
   * Which exports mode to use.
   *
   * {@include ./docs/output-exports.md}
   *
   * @default 'auto'
   */
  exports?: 'auto' | 'named' | 'default' | 'none';
  /**
   * Specify the character set that Rolldown is allowed to use in file hashes.
   *
   * - `'base64'`: Uses url-safe base64 characters (0-9, a-z, A-Z, -, _). This will produce the shortest hashes.
   * - `'base36'`: Uses alphanumeric characters (0-9, a-z)
   * - `'hex'`: Uses hexadecimal characters (0-9, a-f)
   *
   * @default 'base64'
   */
  hashCharacters?: 'base64' | 'base36' | 'hex';
  /**
   * Expected format of generated code.
   *
   * - `'es'`, `'esm'` and `'module'` are the same format, all stand for ES module.
   * - `'cjs'` and `'commonjs'` are the same format, all stand for CommonJS module.
   * - `'iife'` stands for [Immediately Invoked Function Expression](https://developer.mozilla.org/en-US/docs/Glossary/IIFE).
   * - `'umd'` stands for [Universal Module Definition](https://github.com/umdjs/umd).
   *
   * @default 'es'
   *
   * {@include ./docs/output-format.md}
   */
  format?: ModuleFormat;
  /**
   * Whether to generate sourcemaps.
   *
   * - `false`: No sourcemap will be generated.
   * - `true`: A separate sourcemap file will be generated.
   * - `'inline'`: The sourcemap will be appended to the output file as a data URL.
   * - `'hidden'`: A separate sourcemap file will be generated, but the link to the sourcemap (`//# sourceMappingURL` comment) will not be included in the output file.
   *
   * @default false
   */
  sourcemap?: boolean | 'inline' | 'hidden';
  /**
   * The base URL for the links to the sourcemap file in the output file.
   *
   * By default, relative URLs are generated. If this option is set, an absolute URL with that base URL will be generated. This is useful when deploying source maps to a different location than your code, such as a CDN or separate debugging server.
   */
  sourcemapBaseUrl?: string;
  /**
   * The pattern to use for sourcemaps created from entry points, or a function that is called per entry chunk with {@linkcode PreRenderedChunk} to return such a pattern.
   *
   * Patterns support the following placeholders:
   * - `[format]`: The rendering format defined in the output options. The value is any of {@linkcode InternalModuleFormat}.
   * - `[hash]`: A hash based only on the content of the final generated sourcemap.  You can also set a specific hash length via e.g. `[hash:10]`. By default, it will create a base-64 hash. If you need a reduced character set, see {@linkcode hashCharacters | output.hashCharacters}.
   * - `[chunkhash]`: The same hash as the one used for the corresponding generated chunk (if any).
   * - `[name]`: The name of the corresponding chunk.
   *
   * Forward slashes (`/`) can be used to place files in sub-directories. This pattern will also be used for every file when setting the {@linkcode preserveModules | output.preserveModules} option.
   *
   * See also {@linkcode assetFileNames | output.assetFileNames}, {@linkcode chunkFileNames | output.chunkFileNames}.
   *
   * @default the corresponding chunk filename with `.map` appended
   * @since 1.1.5
   */
  sourcemapFileNames?: string | ChunkFileNamesFunction;
  /**
   * Whether to include [debug IDs](https://github.com/tc39/ecma426/blob/main/proposals/debug-id.md) in the sourcemap.
   *
   * When `true`, a unique debug ID will be emitted in source and sourcemaps which streamlines identifying sourcemaps across different builds.
   *
   * @default false
   */
  sourcemapDebugIds?: boolean;
  /**
   * Control which source files are included in the sourcemap ignore list.
   *
   * Files in the ignore list are excluded from debugger stepping and error stack traces.
   *
   * - `false`: Include no source files in the ignore list
   * - `true`: Include all source files in the ignore list
   * - `string`: Files containing this string in their path will be included in the ignore list
   * - `RegExp`: Files matching this regular expression will be included in the ignore list
   * - `function`: Custom function to determine if a source should be ignored
   *
   * :::tip Performance
   * Using static values (`boolean`, `string`, or `RegExp`) is significantly more performant than functions.
   * Calling JavaScript functions from Rust has extremely high overhead, so prefer static patterns when possible.
   * :::
   *
   * @example
   * ```js
   * // ✅ Preferred: Use RegExp for better performance
   * sourcemapIgnoreList: /node_modules/
   *
   * // ✅ Preferred: Use string pattern for better performance
   * sourcemapIgnoreList: "vendor"
   *
   * // ! Use sparingly: Function calls have high overhead
   * sourcemapIgnoreList: (source, sourcemapPath) => {
   *   return source.includes('node_modules') || source.includes('.min.');
   * }
   * ```
   *
   * @default /node_modules/
   */
  sourcemapIgnoreList?: boolean | SourcemapIgnoreListOption | StringOrRegExp;
  /**
   * A transformation to apply to each path in a sourcemap.
   *
   * @example
   * ```js
   * export default defineConfig({
   *   output: {
   *     sourcemap: true,
   *     sourcemapPathTransform: (source, sourcemapPath) => {
   *       // Remove '../src/' prefix from all source paths
   *       return source.replace(/^\.\.\/src\//, '');
   *     },
   *   },
   * });
   * ```
   */
  sourcemapPathTransform?: SourcemapPathTransformOption;
  /**
   * Whether to exclude the original source code from sourcemaps.
   *
   * When `true`, the `sourcesContent` field is omitted from the generated sourcemap,
   * reducing the sourcemap file size. The sourcemap will still contain source file paths
   * and mappings, so debugging works if the original files are available.
   *
   * @default false
   */
  sourcemapExcludeSources?: boolean;
  /**
   * A string to prepend to the bundle before {@linkcode Plugin.renderChunk | renderChunk} hook.
   *
   * See {@linkcode intro | output.intro}, {@linkcode postBanner | output.postBanner} as well.
   *
   * {@include ./docs/output-banner.md}
   */
  banner?: string | AddonFunction;
  /**
   * A string to append to the bundle before {@linkcode Plugin.renderChunk | renderChunk} hook.
   *
   * See {@linkcode outro | output.outro}, {@linkcode postFooter | output.postFooter} as well.
   *
   * {@include ./docs/output-footer.md}
   */
  footer?: string | AddonFunction;
  /**
   * A string to prepend to the bundle after {@linkcode Plugin.renderChunk | renderChunk} hook and minification.
   *
   * See {@linkcode banner | output.banner}, {@linkcode intro | output.intro} as well.
   *
   * {@include ./docs/output-post-banner.md}
   *
   * @since 1.0.0-beta.55
   */
  postBanner?: string | AddonFunction;
  /**
   * A string to append to the bundle after {@linkcode Plugin.renderChunk | renderChunk} hook and minification.
   *
   * See {@linkcode footer | output.footer}, {@linkcode outro | output.outro} as well.
   *
   * {@include ./docs/output-post-footer.md}
   *
   * @since 1.0.0-beta.55
   */
  postFooter?: string | AddonFunction;
  /**
   * A string to prepend inside any {@link OutputOptions.format | format}-specific wrapper.
   *
   * See {@linkcode banner | output.banner}, {@linkcode postBanner | output.postBanner} as well.
   *
   * {@include ./docs/output-intro.md}
   */
  intro?: string | AddonFunction;
  /**
   * A string to append inside any {@link OutputOptions.format | format}-specific wrapper.
   *
   * See {@linkcode footer | output.footer}, {@linkcode postFooter | output.postFooter} as well.
   *
   * {@include ./docs/output-outro.md}
   */
  outro?: string | AddonFunction;
  /**
   * Whether to extend the global variable defined by the {@linkcode OutputOptions.name | name} option in `umd` or `iife` {@link OutputOptions.format | formats}.
   *
   * When `true`, the global variable will be defined as `global.name = global.name || {}`.
   * When `false`, the global defined by name will be overwritten like `global.name = {}`.
   *
   * @default false
   */
  extend?: boolean;
  /**
   * Whether to add a `__esModule: true` property when generating exports for non-ES {@link OutputOptions.format | formats}.
   *
   * This property signifies that the exported value is the namespace of an ES module and that the default export of this module corresponds to the `.default` property of the exported object.
   *
   * - `true`: Always add the property when using {@link OutputOptions.exports | named exports mode}, which is similar to what other tools do.
   * - `"if-default-prop"`: Only add the property when using {@link OutputOptions.exports | named exports mode} and there also is a default export. The subtle difference is that if there is no default export, consumers of the CommonJS version of your library will get all named exports as default export instead of an error or `undefined`.
   * - `false`: Never add the property even if the default export would become a property `.default`.
   *
   * @default 'if-default-prop'
   *
   * {@include ./docs/output-es-module.md}
   */
  esModule?: boolean | 'if-default-prop';
  /**
   * The pattern to use for naming custom emitted assets to include in the build output, or a function that is called per asset with {@linkcode PreRenderedAsset} to return such a pattern.
   *
   * Patterns support the following placeholders:
   * - `[extname]`: The file extension of the asset including a leading dot, e.g. `.css`.
   * - `[ext]`: The file extension without a leading dot, e.g. css.
   * - `[hash]`: A hash based on the content of the asset. You can also set a specific hash length via e.g. `[hash:10]`. By default, it will create a base-64 hash. If you need a reduced character set, see {@linkcode hashCharacters | output.hashCharacters}.
   * - `[name]`: The file name of the asset excluding any extension.
   *
   * Forward slashes (`/`) can be used to place files in sub-directories.
   *
   * See also {@linkcode chunkFileNames | output.chunkFileNames}, {@linkcode entryFileNames | output.entryFileNames}.
   *
   * @default 'assets/[name]-[hash][extname]'
   */
  assetFileNames?: string | AssetFileNamesFunction;
  /**
   * The pattern to use for chunks created from entry points, or a function that is called per entry chunk with {@linkcode PreRenderedChunk} to return such a pattern.
   *
   * Patterns support the following placeholders:
   * - `[format]`: The rendering format defined in the output options. The value is any of {@linkcode InternalModuleFormat}.
   * - `[hash]`: A hash based only on the content of the final generated chunk, including transformations in `renderChunk` and any referenced file hashes. You can also set a specific hash length via e.g. `[hash:10]`. By default, it will create a base-64 hash. If you need a reduced character set, see {@linkcode hashCharacters | output.hashCharacters}.
   * - `[name]`: The file name (without extension) of the entry point, unless the object form of input was used to define a different name.
   *
   * Forward slashes (`/`) can be used to place files in sub-directories. This pattern will also be used for every file when setting the {@linkcode preserveModules | output.preserveModules} option. Note that in this case, `[name]` will include the relative path from the output root and possibly the original file extension if it was not one of `.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`, `.tsx`, `.mts`, or `.cts`.
   *
   * See also {@linkcode assetFileNames | output.assetFileNames}, {@linkcode chunkFileNames | output.chunkFileNames}.
   *
   * @default '[name].js'
   */
  entryFileNames?: string | ChunkFileNamesFunction;
  /**
   * The pattern to use for naming shared chunks created when code-splitting, or a function that is called per chunk with {@linkcode PreRenderedChunk} to return such a pattern.
   *
   * Patterns support the following placeholders:
   * - `[format]`: The rendering format defined in the output options. The value is any of {@linkcode InternalModuleFormat}.
   * - `[hash]`: A hash based only on the content of the final generated chunk, including transformations in `renderChunk` and any referenced file hashes. You can also set a specific hash length via e.g. `[hash:10]`. By default, it will create a base-64 hash. If you need a reduced character set, see {@linkcode hashCharacters | output.hashCharacters}.
   * - `[name]`: The name of the chunk. This can be explicitly set via the {@linkcode codeSplitting | output.codeSplitting} option or when the chunk is created by a plugin via `this.emitFile`. Otherwise, it will be derived from the chunk contents.
   *
   * Forward slashes (`/`) can be used to place files in sub-directories.
   *
   * See also {@linkcode assetFileNames | output.assetFileNames}, {@linkcode entryFileNames | output.entryFileNames}.
   *
   * @default '[name]-[hash].js'
   */
  chunkFileNames?: string | ChunkFileNamesFunction;
  /**
   * Whether to enable chunk name sanitization (replacement of non-URL-safe characters like `\0`, `?` and `*` with `_`).
   *
   * Set `false` to disable the sanitization. You can also provide a custom sanitization function.
   *
   * @default true
   */
  sanitizeFileName?: boolean | SanitizeFileNameFunction;
  /**
   * Control code minification
   *
   * Rolldown uses Oxc Minifier under the hood. See Oxc's [minification documentation](https://oxc.rs/docs/guide/usage/minifier#features) for more details.
   *
   * - `true`: Enable full minification including code compression and dead code elimination
   * - `false`: Disable minification
   * - `'dce-only'`: Only perform dead code elimination without code compression (default)
   * - `MinifyOptions`: Fine-grained control over minification settings
   *
   * @default 'dce-only'
   */
  minify?: boolean | 'dce-only' | MinifyOptions;
  /**
   * Specifies the global variable name that contains the exports of `umd` / `iife` {@link OutputOptions.format | formats}.
   *
   * @example
   * ```js
   * export default defineConfig({
   *   output: {
   *     format: 'iife',
   *     name: 'MyBundle',
   *   }
   * });
   * ```
   * ```js
   * // output
   * var MyBundle = (function (exports) {
   *   // ...
   *   return exports;
   * })({});
   * ```
   *
   * {@include ./docs/output-name.md}
   */
  name?: string;
  /**
   * Specifies `id: variableName` pairs necessary for {@link InputOptions.external | external} imports in `umd` / `iife` {@link OutputOptions.format | formats}.
   * The `id` does not include import attributes.
   *
   * @example
   * ```js
   * export default defineConfig({
   *   external: ['jquery'],
   *   output: {
   *     format: 'iife',
   *     name: 'MyBundle',
   *     globals: {
   *       jquery: '$',
   *     }
   *   }
   * });
   * ```
   * ```js
   * // input
   * import $ from 'jquery';
   * $('body');
   * ```
   * ```js
   * // output
   * (function (jquery) {
   *   // ...
   * })($);
   * ```
   */
  globals?: Record<string, string> | GlobalsFunction;
  /**
   * Maps {@link InputOptions.external | external} module IDs to paths. The ID does not include
   * import attributes.
   *
   * Allows customizing the path used when importing external dependencies.
   * This is particularly useful for loading dependencies from CDNs or custom locations.
   *
   * - Object form: Maps module IDs to their replacement paths
   * - Function form: Takes a module ID and returns its replacement path
   *
   * @example
   * ```js
   * {
   *   paths: {
   *     'd3': 'https://cdn.jsdelivr.net/npm/d3@7'
   *   }
   * }
   * ```
   *
   * @example
   * ```js
   * {
   *   paths: (id) => {
   *     if (id.startsWith('lodash')) {
   *       return `https://cdn.jsdelivr.net/npm/${id}`
   *     }
   *     return id
   *   }
   * }
   * ```
   */
  paths?: Record<string, string> | PathsFunction;
  /**
   * Controls language features in the wrappers and helpers Rolldown generates.
   * To lower syntax in input code, use {@linkcode https://rolldown.rs/reference/InputOptions.transform#target | transform.target}.
   *
   * Rolldown does not support ES5 output. Its runtime helpers can use ES2015 syntax such as
   * arrow functions even with ES5 input and `preset` set to `'es5'`.
   */
  generatedCode?: Partial<GeneratedCodeOptions>;
  /**
   * Whether to generate code to support live bindings for {@link InputOptions.external | external} imports.
   *
   * With the default value of `true`, Rolldown will generate code to support live bindings for external imports.
   *
   * When set to `false`, Rolldown will assume that exports from external modules do not change. This will allow Rolldown to generate smaller code. Note that this can cause issues when there are circular dependencies involving an external dependency.
   *
   * @default true
   *
   * {@include ./docs/output-external-live-bindings.md}
   */
  externalLiveBindings?: boolean;
  /**
   * @deprecated Please use `codeSplitting: false` instead.
   *
   * Whether to inline dynamic imports instead of creating new chunks to create a single bundle.
   *
   * This option can be used only when a single input is provided.
   *
   * @default false
   */
  inlineDynamicImports?: boolean;
  /**
   * Whether to keep external dynamic imports as `import(...)` expressions in CommonJS output.
   *
   * If set to `false`, external dynamic imports will be rewritten to use `require(...)` calls.
   * An `import()` with a second argument, such as `{ with: { type: 'json' } }`, stays an
   * `import()`, because `require()` cannot carry import attributes.
   * This may be necessary to support environments that do not support dynamic `import()` in CommonJS modules like old Node.js versions.
   *
   * @default true
   */
  dynamicImportInCjs?: boolean;
  /**
   * Allows you to do manual chunking. Provided for Rollup compatibility.
   *
   * You could use this option for migration purpose. Under the hood,
   *
   * ```js
   * {
   *   manualChunks: (moduleId, meta) => {
   *     if (moduleId.includes('node_modules')) {
   *       return 'vendor';
   *     }
   *     return null;
   *   }
   * }
   * ```
   *
   * will be transformed to
   *
   * ```js
   * {
   *   codeSplitting: {
   *     groups: [
   *       {
   *         name(moduleId) {
   *           if (moduleId.includes('node_modules')) {
   *             return 'vendor';
   *           }
   *           return null;
   *         },
   *       },
   *     ],
   *   }
   * }
   *
   * ```
   *
   * Note that unlike Rollup, object form is not supported.
   *
   * @deprecated
   * Please use {@linkcode codeSplitting | output.codeSplitting} instead.
   *
   * :::warning
   * If `manualChunks` and `codeSplitting` are both specified, `manualChunks` option will be ignored.
   * :::
   */
  manualChunks?: ManualChunksFunction;
  /**
   * Controls how code splitting is performed.
   *
   * - `true`: Default behavior, automatic code splitting. **(default)**
   * - `false`: Inline all dynamic imports into a single bundle (equivalent to deprecated `inlineDynamicImports: true`).
   * - `object`: Advanced manual code splitting configuration.
   *
   * For deeper understanding, please refer to the in-depth [documentation](https://rolldown.rs/in-depth/manual-code-splitting).
   *
   * {@include ./docs/output-code-splitting.md}
   *
   * @example
   * **Basic vendor chunk**
   * ```js
   * export default defineConfig({
   *   output: {
   *     codeSplitting: {
   *       minSize: 20000,
   *       groups: [
   *         {
   *           name: 'vendor',
   *           test: /node_modules/,
   *         },
   *       ],
   *     },
   *   },
   * });
   * ```
   * {@include ./docs/output-code-splitting-example.md}
   *
   * @default true
   * @since 1.0.0-beta.60
   */
  codeSplitting?: boolean | CodeSplittingOptions;
  /**
   * @deprecated Please use {@linkcode codeSplitting | output.codeSplitting} instead.
   *
   * Allows you to do manual chunking.
   *
   * :::warning
   * If `advancedChunks` and `codeSplitting` are both specified, `advancedChunks` option will be ignored.
   * :::
   */
  advancedChunks?: {
    includeDependenciesRecursively?: boolean;
    minSize?: number;
    maxSize?: number;
    maxModuleSize?: number;
    minModuleSize?: number;
    minShareCount?: number;
    groups?: CodeSplittingGroup[];
  };
  /**
   * Controls how legal comments are preserved in the output.
   *
   * - `none`: no legal comments
   * - `inline`: preserve legal comments that contain `@license`, `@preserve` or starts with `//!` `/*!`
   *
   * @deprecated Use `comments.legal` instead. When both `legalComments` and `comments.legal` are set, `comments.legal` takes priority.
   */
  legalComments?: 'none' | 'inline';
  /**
   * Control which comments are preserved in the output.
   *
   * - `true`: Preserve legal, annotation, and JSDoc comments (default)
   * - `false`: Strip all comments
   * - Object: Granular control over comment categories
   *
   * Note: Regular line and block comments without these markers
   * are always removed regardless of this option.
   *
   * When both `legalComments` and `comments.legal` are set, `comments.legal` takes priority.
   *
   * @default true
   */
  comments?: boolean | CommentsOptions;
  /**
   * The list of plugins to use only for this output.
   *
   * @see {@linkcode InputOptions.plugins | plugins}
   */
  plugins?: RolldownOutputPluginOption;
  /**
   * Whether to add a polyfill for `require()` function in non-CommonJS formats.
   *
   * This option is useful when you want to inject your own `require` implementation.
   *
   * @default true
   */
  polyfillRequire?: boolean;
  /**
   * This option is not implemented yet.
   * @hidden
   */
  hoistTransitiveImports?: false;
  /**
   * Whether to use preserve modules mode.
   *
   * {@include ./docs/output-preserve-modules.md}
   *
   * @default false
   */
  preserveModules?: boolean;
  /**
   * Specifies the directory name for "virtual" files that might be emitted by plugins when using {@link OutputOptions.preserveModules | preserve modules mode}.
   *
   * @default '_virtual'
   */
  virtualDirname?: string;
  /**
   * A directory path to input modules that should be stripped away from {@linkcode dir | output.dir} when using {@link OutputOptions.preserveModules | preserve modules mode}.
   *
   * {@include ./docs/output-preserve-modules-root.md}
   */
  preserveModulesRoot?: string;
  /**
   * Whether to convert top-level `let` and `const` declarations into `var` declarations.
   *
   * Enabling this option can improve runtime performance of the generated code in
   * certain environments by avoiding Temporal Dead Zone (TDZ) checks. Only declarations
   * in the module's top-level scope are rewritten — declarations inside nested scopes
   * (functions, blocks, etc.) are left as-is.
   *
   * Note:
   * - Top-level `class X {}` declarations are always emitted as `var X = class {}` so
   *   rolldown can hoist them alongside other top-level bindings; this transform is
   *   independent of `topLevelVar`.
   * - Top-level `function` declarations are never rewritten.
   *
   * @since 1.0.0-beta.25
   * @default false
   *
   * {@include ./docs/output-top-level-var.md}
   */
  topLevelVar?: boolean;
  /**
   * Whether to minify internal exports as single letter variables to allow for better minification.
   *
   * @default
   * `true` for format `es` or if `output.minify` is `true` or object, `false` otherwise
   *
   * {@include ./docs/output-minify-internal-exports.md}
   */
  minifyInternalExports?: boolean;
  /**
   * Clean output directory ({@linkcode dir | output.dir}) before emitting output.
   *
   * @since 1.0.0-beta.44
   * @default false
   *
   * {@include ./docs/output-clean-dir.md}
   */
  cleanDir?: boolean;
  /**
   * Keep `name` property of functions and classes after bundling.
   *
   * When enabled, the bundler will preserve the original `name` property value of functions and
   * classes in the output. This is useful for debugging and some frameworks that rely on it for
   * registration and binding purposes.
   *
   * {@include ./docs/output-keep-names.md}
   *
   * @default false
   */
  keepNames?: boolean;
  /**
   * Preserve source module execution order across generated chunks.
   *
   * When enabled, Rolldown wraps ESM modules so their bodies run in source order regardless of chunk placement. Interop wrappers for CommonJS and require-of-ESM modules are unchanged, and external modules are not affected. `experimental.onDemandWrapping` replaces wrap-all with a conservative plan derived from predicted chunk execution hazards.
   *
   * Without this option, a module in an entry chunk runs after the common chunks that the entry imports, even when the entry imports it first. See [Respecting Execution Order doesn't take precedence](https://rolldown.rs/in-depth/automatic-code-splitting#respecting-execution-order-doesn-t-take-precedence).
   *
   * > [!WARNING]
   * > Enabling this option increases bundle size because wrapped modules need runtime init helpers.
   *
   * [`inlineChunks`](https://rolldown.rs/reference/OutputOptions.codeSplitting#inlinechunks)
   * with a `maxSize` above `0` turns this option on when it is omitted.
   *
   * @default false
   * @since 1.0.0-rc.1
   */
  strictExecutionOrder?: boolean;
  /**
   * Whether to always output `"use strict"` directive in non-ES module outputs.
   *
   * - `true` - Always emit `"use strict"` at the top of the output (not applicable for ESM format since ESM is always strict).
   * - `false` - Never emit `"use strict"` in the output.
   * - `'auto'` - Respect the `"use strict"` directives from the source code.
   *
   * See [In-depth directive guide](https://rolldown.rs/in-depth/directives) for more details.
   *
   * @default 'auto'
   */
  strict?: boolean | 'auto';
}

/**
 * Built-in module tag names computed by rolldown.
 *
 * - `'$initial'` — the module is loaded when a user-defined entry starts, before the entry's own code runs. A module that only `import()` brings in is not `$initial`. Tags are assigned when chunks are planned, so a module stays `$initial` even if a later step, such as inlining a constant, removes the entry's import of it and only an `import()` loads it.
 *
 * @category Code Splitting
 */
export type BuiltinModuleTag = '$initial';

/** @category Code Splitting */
export type CodeSplittingGroup = {
  /**
   * `debugName` gives this group a label in the bundler timing report.
   *
   * Set this option when `name` is a function. This option does not change the chunk name.
   *
   * @since 1.2.10
   */
  debugName?: string;
  /**
   * Name of the group. It will be also used as the name of the chunk and replace the `[name]` placeholder in the {@linkcode OutputOptions.chunkFileNames | output.chunkFileNames} option.
   *
   * For example,
   *
   * ```js
   * import { defineConfig } from 'rolldown';
   *
   * export default defineConfig({
   *   output: {
   *     codeSplitting: {
   *       groups: [
   *         {
   *           name: 'libs',
   *           test: /node_modules/,
   *         },
   *       ],
   *     },
   *   },
   * });
   * ```
   * will create a chunk named `libs-[hash].js` in the end.
   *
   * It's ok to have the same name for different groups. Rolldown will deduplicate the chunk names if necessary.
   *
   * #### Dynamic `name()`
   *
   * If `name` is a function, it will be called with the module id as the argument. The function should return a string or `null`. If it returns `null`, the module will be ignored by this group.
   *
   * Notice, each returned new name will be treated as a separate group.
   *
   * For example,
   *
   * ```js
   * import { defineConfig } from 'rolldown';
   *
   * export default defineConfig({
   *   output: {
   *     codeSplitting: {
   *       groups: [
   *         {
   *           name: (moduleId) => moduleId.includes('node_modules') ? 'libs' : 'app',
   *           minSize: 100 * 1024,
   *         },
   *       ],
   *     },
   *   },
   * });
   * ```
   *
   * :::warning
   * Constraints like `minSize`, `maxSize`, etc. are applied separately for different names returned by the function.
   * :::
   *
   * :::warning
   * Rolldown calls a function `name` once for each captured module, in a deterministic order. It calls `test` for every candidate module of the group first. Do not read a "current module" variable that `test` wrote, because that variable holds the last module `test` saw. Store such state under the module id instead.
   * :::
   */
  name: string | CodeSplittingNameFunction;
  /**
   * Controls which modules are captured in this group.
   *
   * - If `test` is a string, the module whose id contains the string will be captured.
   * - If `test` is a regular expression, the module whose id matches the regular expression will be captured.
   * - If `test` is a function, modules for which `test(id)` returns `true` will be captured.
   * - If `test` is empty, any module will be considered as matched.
   *
   * :::warning
   * When using regular expression, it's recommended to use `[\\/]` to match the path separator instead of `/` to avoid potential issues on Windows.
   * - ✅ Recommended: `/node_modules[\\/]react/`
   * - ❌ Not recommended: `/node_modules/react/`
   * :::
   *
   * :::warning
   * Rolldown calls a function `test` once for each candidate module, in a deterministic order. It makes every `test` call of a group before it makes the first `name` call of that group. Rolldown processes the groups in the order that you declare them.
   * :::
   */
  test?: StringOrRegExp | CodeSplittingTestFunction;
  /**
   * Priority of the group. Group with higher priority will be chosen first to match modules and create chunks. When converting the group to a chunk, modules of that group will be removed from other groups.
   *
   * If two groups have the same priority, the group whose index is smaller will be chosen.
   *
   * @example
   * ```js
   * import { defineConfig } from 'rolldown';
   *
   * export default defineConfig({
   *   output: {
   *     codeSplitting: {
   *       groups: [
   *         {
   *           name: 'react',
   *           test: /node_modules[\\/]react/,
   *           priority: 2,
   *         },
   *         {
   *           name: 'other-libs',
   *           test: /node_modules/,
   *           priority: 1,
   *         },
   *       ],
   *     },
   *   },
   * });
   * ```
   *
   * @default 0
   */
  priority?: number;
  /**
   * Minimum size in bytes of the desired chunk. If the accumulated size of the captured modules by this group is smaller than this value, it will be ignored. Modules in this group will fall back to the `automatic chunking` if they are not captured by any other group.
   *
   * @default 0
   */
  minSize?: number;
  /**
   * Controls if a module should be captured based on how many entry chunks reference it.
   *
   * @default 1
   */
  minShareCount?: number;
  /**
   * If the accumulated size in bytes of the captured modules by this group is larger than this value, this group will be split into multiple groups that each has size close to this value.
   *
   * @default Infinity
   */
  maxSize?: number;
  /**
   * Controls whether a module can only be captured if its size in bytes is smaller than or equal to this value.
   *
   * @default Infinity
   */
  maxModuleSize?: number;
  /**
   * Controls whether a module can only be captured if its size in bytes is larger than or equal to this value.
   *
   * @default 0
   */
  minModuleSize?: number;
  /**
   * When `false` (default), all matching modules are merged into a single chunk.
   * Every entry that uses any of these modules must load the entire chunk — even
   * modules it doesn't need.
   *
   * When `true`, matching modules are grouped by which entries actually import them.
   * Modules shared by the same set of entries go into the same chunk, while modules
   * shared by a different set go into a separate chunk. This way, each entry only
   * loads the code it actually uses.
   *
   * Example: entries A, B, C all match a `"vendor"` group.
   * - `moduleX` is used by A, B, C
   * - `moduleY` is used by A, B only
   *
   * With `entriesAware: false` → one `vendor` chunk with both modules; C loads `moduleY` unnecessarily.
   * With `entriesAware: true`  → `vendor~A~B~C` (moduleX, loaded by all) + `vendor~A~B` (moduleY, loaded by A and B only).
   *
   * @default false
   * @since 1.0.0-rc.5
   */
  entriesAware?: boolean;
  /**
   * Size threshold in bytes for merging small `entriesAware` subgroups into the
   * closest neighboring subgroup.
   *
   * This option only works when {@linkcode CodeSplittingGroup.entriesAware | entriesAware}
   * is `true`. Set to `0` to disable subgroup merging.
   *
   * @default 0
   * @since 1.0.0-rc.5
   */
  entriesAwareMergeThreshold?: number;
  /**
   * Whether to include captured modules' dependencies.
   *
   * Enabling this option reduces the chance of generating circular chunks.
   *
   * If you want to disable this behavior, it's recommended to enable
   * {@linkcode OutputOptions.strictExecutionOrder | strictExecutionOrder} to avoid generating invalid chunks.
   *
   * When a group sets this to `false`, it supports setting
   * {@linkcode InputOptions.preserveEntrySignatures | preserveEntrySignatures} to `false` or `'allow-extension'`.
   * `'strict'` requires `strictExecutionOrder`.
   * Rolldown rejects `'exports-only'` for these groups.
   * If the signature is omitted, Rolldown warns and uses `'allow-extension'`.
   *
   * @default true
   * @since 1.1.0
   */
  includeDependenciesRecursively?: boolean;
  /**
   * Filter modules by tags. Only modules that have **all** specified tags
   * are captured by this group. Combines with `test` and other filters —
   * a module must match all criteria.
   *
   * Tags only select the modules the group captures: with
   * {@linkcode CodeSplittingGroup.includeDependenciesRecursively | includeDependenciesRecursively}
   * enabled (the default), their dependencies join the group whatever their tags.
   * Set it to `false` to keep only the tagged modules.
   *
   * Built-in tags: `'$initial'` (the module is loaded when a user-defined entry starts).
   *
   * @see {@link https://rolldown.rs/in-depth/manual-code-splitting | Manual Code Splitting}
   *
   * @example
   * ```js
   * { name: 'initial-deps', tags: ['$initial'], maxSize: 1048576 }
   * ```
   *
   * @since 1.0.0-rc.16
   */
  tags?: BuiltinModuleTag[];
};

/**
 * Alias for {@linkcode CodeSplittingGroup}. Use this type for the `codeSplitting.groups` option.
 *
 * @deprecated Please use {@linkcode CodeSplittingGroup} instead.
 *
 * @category Code Splitting
 */
export type AdvancedChunksGroup = CodeSplittingGroup;

/**
 * Options for [`output.codeSplitting.inlineChunks`](https://rolldown.rs/reference/OutputOptions.codeSplitting#inlinechunks).
 *
 * See the [Inline Chunks guide](https://rolldown.rs/in-depth/inline-chunks)
 * for how inlining works, its tradeoffs, and compatibility with plugins.
 *
 * @category Code Splitting
 */
export type InlineChunksOptions = {
  /**
   * Inline eligible automatic common chunks whose size is strictly smaller than this value.
   * Size is the sum of their modules' sizes in bytes, before rendering, minification and
   * compression. A module's size is the `declaredModuleSize` a `load` or `transform` hook
   * returns, or else the size of its transformed source.
   *
   * Must be a non-negative safe integer or `Infinity`. `0` disables inlining.
   * `Infinity` removes the size limit.
   *
   * With an explicit `output.strictExecutionOrder: false`, a common chunk is inlined only when
   * each of its modules is wrapped or its own top-level effects do no more than initialize its
   * bindings; see the guide's "Without strict execution order" section.
   *
   * @default 0
   */
  maxSize?: number;
  /**
   * Keep a common chunk as a file when its size times the number of files beyond the first that
   * would print a copy reaches this value. Size is measured as for `maxSize`.
   *
   * Must be a non-negative safe integer or `Infinity`. `Infinity` removes the limit.
   *
   * @default 51200
   * @since 1.3.4
   */
  maxDuplicatedSize?: number;
  /**
   * A matcher for module ids, or an array of them: a string (matched as a regular expression), a
   * RegExp, or a function, each applied like {@linkcode CodeSplittingGroup.test | test}. A common
   * chunk is not inlined when any of its modules matches any matcher.
   */
  exclude?:
    | StringOrRegExp
    | CodeSplittingTestFunction
    | Array<StringOrRegExp | CodeSplittingTestFunction>;
};

/**
 * @deprecated Use {@linkcode InlineChunksOptions}.
 *
 * @category Code Splitting
 */
export type ExperimentalInlineCommonChunksOptions = InlineChunksOptions;

/**
 * Configuration options for advanced code splitting.
 *
 * @category Code Splitting
 */
export type CodeSplittingOptions = {
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.includeDependenciesRecursively | group.includeDependenciesRecursively}, if it's not specified in the group.
   */
  includeDependenciesRecursively?: boolean;
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.minSize | group.minSize}, if it's not specified in the group.
   */
  minSize?: number;
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.maxSize | group.maxSize}, if it's not specified in the group.
   */
  maxSize?: number;
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.maxModuleSize | group.maxModuleSize}, if it's not specified in the group.
   */
  maxModuleSize?: number;
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.minModuleSize | group.minModuleSize}, if it's not specified in the group.
   */
  minModuleSize?: number;
  /**
   * Global fallback of {@linkcode CodeSplittingGroup.minShareCount | group.minShareCount}, if it's not specified in the group.
   */
  minShareCount?: number;
  /**
   * Groups to be used for code splitting.
   */
  groups?: CodeSplittingGroup[];
  /**
   * Inline small automatic common chunks into their consumers.
   * This duplicates code and adds runtime overhead.
   *
   * Set `maxSize` above `0` to enable it. Requires {@linkcode OutputOptions.format | output.format: 'es'}
   * and an explicit {@linkcode InputOptions.preserveEntrySignatures | preserveEntrySignatures} of
   * `false` to allow removing unused entry exports or `'exports-only'` to preserve them.
   * Requires {@linkcode OutputOptions.strictExecutionOrder | strictExecutionOrder},
   * which is enabled automatically when omitted.
   * Incompatible with {@linkcode OutputOptions.preserveModules | output.preserveModules}.
   *
   * With `'exports-only'`, a shared chunk stays a file when it declares a binding that an entry exports.
   *
   * Plugins must support modules appearing in multiple output chunks. See the
   * [Inline Chunks guide](https://rolldown.rs/in-depth/inline-chunks)
   * for behavior, tradeoffs and plugin compatibility.
   *
   * @example
   * ```js
   * import { defineConfig } from 'rolldown';
   *
   * export default defineConfig({
   *   preserveEntrySignatures: false,
   *   output: {
   *     format: 'es',
   *     codeSplitting: {
   *       inlineChunks: {
   *         maxSize: 10 * 1024, // Example threshold in bytes.
   *       },
   *     },
   *   },
   * });
   * ```
   *
   * @since 1.5.0
   */
  inlineChunks?: InlineChunksOptions;
  /**
   * @deprecated Use [`inlineChunks`](https://rolldown.rs/reference/OutputOptions.codeSplitting#inlinechunks).
   * @since 1.2.12
   */
  experimentalInlineCommonChunks?: ExperimentalInlineCommonChunksOptions;
};

/**
 * Alias for {@linkcode CodeSplittingOptions}. Use this type for the `codeSplitting` option.
 *
 * @deprecated Please use {@linkcode CodeSplittingOptions} instead.
 *
 * @category Code Splitting
 */
export type AdvancedChunksOptions = CodeSplittingOptions;

interface OverwriteOutputOptionsForCli {
  banner?: string;
  footer?: string;
  postBanner?: string;
  postFooter?: string;
  intro?: string;
  outro?: string;
  esModule?: boolean;
  globals?: Record<string, string>;
  codeSplitting?:
    | boolean
    | {
        minSize?: number;
        minShareCount?: number;
      };
  advancedChunks?: {
    minSize?: number;
    minShareCount?: number;
  };
}

export type OutputCliOptions = Omit<
  OutputOptions,
  keyof OverwriteOutputOptionsForCli | 'sourcemapIgnoreList' | 'sourcemapPathTransform'
> &
  OverwriteOutputOptionsForCli;
