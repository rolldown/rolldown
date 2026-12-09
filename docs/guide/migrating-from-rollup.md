# Migrating from Rollup

Most Rollup plugins work with Rolldown, so you can start a migration without rewriting your build.
Install `rolldown` alongside Rollup and try your existing config.

```sh
npm install -D rolldown
npx rolldown -c rollup.config.js
```

Load each entry the way your consumers do. Once the builds agree, rename the config to `rolldown.config.js` and change your build script to `rolldown -c`.

## Remove overlapping plugins

Rolldown has built-in replacements for these plugins. Remove one at a time and rebuild.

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

Keep any type checking, declaration generation, or custom resolution your project depends on. See [Rolldown Features](./features) for the built-in options.

## Migrate manual chunks

Rolldown accepts the function form of Rollup’s [`output.manualChunks`](/reference/OutputOptions.manualChunks). For an object such as `{ editor: ['marked'] }`, define a [chunk group](/in-depth/manual-code-splitting) matching the package’s files. If both options are configured, [`output.codeSplitting`](/reference/OutputOptions.codeSplitting) takes precedence.

## Check the output and plugin behavior

A Rolldown build can succeed and still behave differently from your Rollup build.

- An unexpected `default` property on a CommonJS import? Check the [importer’s module format](/in-depth/bundling-cjs#ambiguous-default-import-from-cjs-modules).
- A plugin collects entries twice or keeps stale state in watch mode? Rolldown runs build hooks for each output. The `options` hook runs once per output when Rolldown creates the watcher. Reset per-build state in `buildStart`. [Plugin compatibility](/apis/plugin-api#rollup-compatibility)
