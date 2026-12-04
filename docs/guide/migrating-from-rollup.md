# Migrating from Rollup

Install `rolldown` alongside Rollup and try your existing config.

```sh
npm install -D rolldown
npx rolldown -c rollup.config.js
```

Load each entry the way your consumers do. Once the builds agree, rename the config to `rolldown.config.js` and change your build script to `rolldown -c`.

## Remove overlapping plugins

Rolldown handles TypeScript, JSX, npm package resolution, and CommonJS. Remove one redundant plugin at a time and rebuild. Keep any type checking, declaration generation, or custom resolution your project depends on. [Built-in features](./features)

## Migrate manual chunks

Rolldown accepts the function form of Rollup’s [`output.manualChunks`](/reference/OutputOptions.manualChunks). For an object such as `{ editor: ['marked'] }`, define a [chunk group](/in-depth/manual-code-splitting) matching the package’s files. If both options are configured, [`output.codeSplitting`](/reference/OutputOptions.codeSplitting) takes precedence.

## Check the output

- An unexpected `default` property on a CommonJS import? Check the [importer’s module format](/in-depth/bundling-cjs#ambiguous-default-import-from-cjs-modules).
- A plugin accumulates entries twice or keeps stale state in watch mode? Each output runs its own build hooks. Watch rebuilds skip the `options` hook. [Plugin compatibility](/apis/plugin-api#rollup-compatibility)
