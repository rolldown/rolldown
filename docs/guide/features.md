# Rolldown Features {#notable-features}

Common build tasks such as compiling TypeScript, bundling CommonJS, and minifying are built into Rolldown.
Rollup needs a plugin for each of them.
If you have a Rollup config, start with [Migrating from Rollup](./migrating-from-rollup).

## Choose a platform {#platform-presets}

Set [`platform: 'node'`](/reference/InputOptions.platform) for a Node CLI or `'browser'` for a web app. Use `'neutral'` to omit platform-specific package conditions. [Configure a build](./configuration#choose-a-platform)

Like [esbuild's `platform` option](https://esbuild.github.io/api/#platform), `platform` sets defaults for module resolution and `process.env.NODE_ENV`.

## Resolve imports {#module-resolution}

Rolldown resolves files, npm packages, `#` imports from `package.json`, and TypeScript `paths`.
Use [`resolve.alias`](/reference/InputOptions.resolve#alias) to remap an import for one build.
See [Resolving Imports](./resolution) for examples.

Rolldown resolves imports with [oxc-resolver](https://github.com/oxc-project/oxc-resolver), a Rust port of webpack's [enhanced-resolve](https://github.com/webpack/enhanced-resolve).

## Transform TypeScript and JSX {#built-in-transforms}

Import `.ts` and `.tsx` directly. Set [`transform.target`](/reference/InputOptions.transform#target) to lower JavaScript syntax and run `tsc --noEmit` to check types. [Source transforms](./transforms)

## Bundle CommonJS {#cjs-support}

Import a CommonJS dependency from an ES module or use `require()` inside a bundled dependency. [CommonJS interop](/in-depth/bundling-cjs)

## Import assets and data {#module-types}

Set [`moduleTypes: { '.md': 'text' }`](/reference/InputOptions.moduleTypes) to read Markdown as a string. Use `'asset'` to emit a file and import its path. [Assets and module types](/in-depth/module-types)

Like [esbuild's `loader` option](https://esbuild.github.io/api/#loader), `moduleTypes` maps file extensions to module types.

## Define build-time constants {#define}

Set [`transform.define`](/reference/InputOptions.transform#define) to replace a global with a constant, for example `__DEBUG__` with `false` to remove debug-only branches. [Build-time constants](./transforms#replace-a-build-time-constant)

`transform.define` works like [esbuild's `define`](https://esbuild.github.io/api/#define), and like [Vite's `define`](https://vite.dev/config/shared-options.html#define) during `vite build`.

## Inject imports {#inject}

Use [`transform.inject`](/reference/InputOptions.transform#inject) to supply an undeclared name such as `Buffer` from a package. To limit the shim to selected files, use the [inject plugin](/builtin-plugins/inject).

`transform.inject` works like [`@rollup/plugin-inject`](https://github.com/rollup/plugins/tree/master/packages/inject) and is similar in concept to [esbuild's `inject` option](https://esbuild.github.io/api/#inject).

## Split code into chunks {#manual-code-splitting}

Load a feature with `import()` as shown in [Code Splitting](./code-splitting).
Set [`output.codeSplitting.groups`](/reference/OutputOptions.codeSplitting#groups) to choose which modules share a file.
See [the chunk group example](./code-splitting#put-a-dependency-in-its-own-chunk).

Chunk groups are similar to webpack's [`optimization.splitChunks`](https://webpack.js.org/plugins/split-chunks-plugin/#optimizationsplitchunks).

## Minify and add source maps {#minification}

Set [`output.minify: true`](/reference/OutputOptions.minify) to shrink the JavaScript and [`output.sourcemap: true`](/reference/OutputOptions.sourcemap) to map stack traces back to source. [Production output](./production)
