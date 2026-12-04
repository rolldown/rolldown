# Migrating from Rollup

Install `rolldown` alongside Rollup and try your existing config.

```sh
npm install -D rolldown
npx rolldown -c rollup.config.js
```

Load each entry the way your consumers do. Once the builds agree, rename the config to `rolldown.config.js` and change your build script to `rolldown -c`.

## Remove overlapping plugins

Remove one redundant plugin at a time and rebuild.
Keep any type checking, declaration generation, or custom resolution your project depends on.
See [Rolldown Features](./features) for the built-in options.

| Rollup plugin                                                          | Rolldown feature                                               |
| ---------------------------------------------------------------------- | -------------------------------------------------------------- |
| `@rollup/plugin-alias`                                                 | [`resolve.alias`](/reference/InputOptions.resolve#alias)       |
| `@rollup/plugin-commonjs`                                              | [CommonJS support](/in-depth/bundling-cjs)                     |
| `@rollup/plugin-inject`                                                | [`transform.inject`](/reference/InputOptions.transform#inject) |
| `@rollup/plugin-replace`                                               | [`replacePlugin`](/builtin-plugins/replace)                    |
| `@rollup/plugin-node-resolve`                                          | [Package resolution](/guide/resolution)                        |
| `@rollup/plugin-json`                                                  | JSON imports                                                   |
| `@rollup/plugin-swc`, `@rollup/plugin-babel`, `@rollup/plugin-sucrase` | [TypeScript and JSX transforms](/guide/transforms)             |
| `@rollup/plugin-terser`                                                | [`output.minify`](/reference/OutputOptions.minify)             |

## Migrate manual chunks

Rolldown accepts the function form of Rollup’s [`output.manualChunks`](/reference/OutputOptions.manualChunks). For an object such as `{ editor: ['marked'] }`, define a [chunk group](/in-depth/manual-code-splitting) matching the package’s files. If both options are configured, [`output.codeSplitting`](/reference/OutputOptions.codeSplitting) takes precedence.

## Check the output and plugin behavior

- An unexpected `default` property on a CommonJS import? Check the [importer’s module format](/in-depth/bundling-cjs#ambiguous-default-import-from-cjs-modules).
- Rollup runs build hooks once for all outputs and calls `options` on each watch rebuild.
  Rolldown runs build hooks for each output and calls `options` for each output when it creates the watcher.
  Use `buildStart` for state a plugin needs to reset on each rebuild.
  See [Plugin compatibility](/apis/plugin-api#rollup-compatibility).
