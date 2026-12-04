# Migrating from Rollup

Many Rollup configs and plugins work with Rolldown. Start with the same entry points, output formats, and externals. Replace the CLI in your build script with `rolldown -c`. If the configuration file is named `rollup.config.js`, pass it explicitly with `rolldown -c rollup.config.js`.

## Remove overlapping plugins

Rolldown already handles TypeScript, JSX, package resolution, and CommonJS. Remove the corresponding Rollup plugin once you’ve checked whether it also does something your build needs, such as generating declarations or applying custom resolution rules. See the [built-in features](./features) to match those tasks to Rolldown options.

## Migrate manual chunks

Rolldown accepts the function form of Rollup’s `output.manualChunks`. For an object such as `{ editor: ['marked'] }`, define a [chunk group](/in-depth/manual-code-splitting) that matches the resolved package files. Use one chunking API per output. If both are configured, `output.codeSplitting` takes precedence.

## Check the output

Load each entry using the same runtime and import style your consumers use. If a default import from a compiled CommonJS package has an unexpected shape, check [CommonJS interop](/in-depth/bundling-cjs#ambiguous-default-import-from-cjs-modules).

Test plugins that keep state across outputs or watch rebuilds. Each output gets its own build hooks. Watch rebuilds do not rerun the `options` hook. See [plugin compatibility](/apis/plugin-api).
