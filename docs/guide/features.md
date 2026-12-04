# Rolldown Features {#notable-features}

Rolldown can resolve your imports, transform TypeScript and JSX, and split and minify the result in one build. If you already have a Rollup config, see [Migrating from Rollup](./migrating-from-rollup).

## Choose a platform {#platform-presets}

Set `platform` to `'browser'`, `'node'`, or `'neutral'` to choose how Rolldown resolves packages for the runtime. For example, a Node build can leave Node built-ins external and still emit ES modules. [Configure a build](./configuration#choose-a-platform)

## Resolve imports {#module-resolution}

Rolldown resolves relative imports, packages, and paths from TypeScript configuration files. Use `resolve.alias` to substitute a different implementation in one build. [Resolve imports](./resolution)

## Transform TypeScript and JSX {#built-in-transforms}

Import a `.ts` or `.tsx` file directly. Rolldown strips type annotations, transforms JSX, and can lower JavaScript syntax for a target such as ES2019. Run the TypeScript compiler separately for type checking. [TypeScript and JSX](./transforms)

## Bundle CommonJS {#cjs-support}

An ES module can import a CommonJS dependency that assigns to `module.exports`. Rolldown handles the conversion while preserving on-demand execution for bundled `require()` calls. [CommonJS interop](/in-depth/bundling-cjs)

## Import assets and data {#module-types}

Use `moduleTypes` to choose what an import gives you. For example, `moduleTypes: { '.md': 'text' }` lets a module import a Markdown file as a string. The `asset` type emits a separate file and supplies its path. [Assets and module types](/in-depth/module-types)

## Define build-time constants {#define}

Use `transform.define` to replace a global identifier or property access with a JavaScript expression. For example, a release build can replace `__DEBUG__` with `false` so Rolldown can remove debug-only branches. [Build-time constants](./transforms#replace-a-build-time-constant)

## Inject imports {#inject}

Use `transform.inject` when a module expects a name such as `Buffer` to be available globally. Rolldown adds the import where the name is used. To apply a shim to selected files, use the [inject plugin](/builtin-plugins/inject).

## Split code into chunks {#manual-code-splitting}

A dynamic `import()` lets a browser load a feature on demand. To control which modules share an output file, set `output.codeSplitting.groups`. [Load code on demand](./code-splitting) · [Configure chunk groups](/in-depth/manual-code-splitting)

## Minify the output {#minification}

Set `output.minify: true` to shrink the generated JavaScript. Enable `output.sourcemap` if you want stack traces to point back to your source. [Production output](./production)
