# Rolldown Features {#notable-features}

Rolldown resolves, transforms, and bundles your imports in one build. Bringing an existing config? Start with [Migrating from Rollup](./migrating-from-rollup).

## Choose a platform {#platform-presets}

Set `platform: 'node'` for a Node CLI or `'browser'` for a web app. Use `'neutral'` to omit platform-specific package conditions. [Configure a build](./configuration#choose-a-platform)

## Resolve imports {#module-resolution}

Rolldown resolves files, npm packages, and TypeScript path aliases. Use `resolve.alias` to substitute an implementation for a particular build. [Resolve imports](./resolution)

## Transform TypeScript and JSX {#built-in-transforms}

Import `.ts` and `.tsx` directly. Set `transform.target` to lower JavaScript syntax and run `tsc --noEmit` to check types. [TypeScript and JSX](./transforms)

## Bundle CommonJS {#cjs-support}

Import a CommonJS dependency from an ES module or use `require()` inside a bundled dependency. [CommonJS interop](/in-depth/bundling-cjs)

## Import assets and data {#module-types}

Set `moduleTypes: { '.md': 'text' }` to read Markdown as a string. Use `'asset'` to emit a file and import its path. [Assets and module types](/in-depth/module-types)

## Define build-time constants {#define}

Set `transform.define` to replace a global with a constant, for example `__DEBUG__` with `false` to remove debug-only branches. [Build-time constants](./transforms#replace-a-build-time-constant)

## Inject imports {#inject}

Use `transform.inject` to supply an undeclared name such as `Buffer` from a package. To limit the shim to selected files, use the [inject plugin](/builtin-plugins/inject).

## Split code into chunks {#manual-code-splitting}

Load a feature with `import()`. Use `output.codeSplitting.groups` to choose which modules share a file. [Code splitting](./code-splitting) · [Chunk groups](/in-depth/manual-code-splitting)

## Minify the output {#minification}

Set `output.minify: true` to shrink the JavaScript and `output.sourcemap: true` to map stack traces back to source. [Production output](./production)
