# Migrating from Rollup

Many Rollup configs and plugins work with Rolldown. Start with the same entry points, output formats, and externals. Replace the CLI in your build script with `rolldown -c`. If the configuration file is named `rollup.config.js`, pass it explicitly with `rolldown -c rollup.config.js`.

## Remove overlapping transforms {#built-in-transforms}

Rolldown handles [TypeScript and JSX](./transforms), <span id="module-resolution"></span>resolves [package imports](./resolution), and <span id="cjs-support"></span>bundles [CommonJS dependencies](/in-depth/bundling-cjs). If a plugin also performs type checking, generates declarations, or uses custom resolution rules, account for those tasks before removing it.

| Task                                                                            | Rolldown setting                                                 |
| ------------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| <span id="platform-presets"></span>Select browser or Node package entries       | [`platform`](./configuration#choose-a-platform)                  |
| <span id="define"></span>Replace a global with a constant                       | [`transform.define`](./transforms#replace-a-build-time-constant) |
| <span id="inject"></span>Supply a missing global from a module                  | [`transform.inject`](/reference/InputOptions.transform#inject)   |
| <span id="module-types"></span>Import text or emit an image                     | [`moduleTypes`](/in-depth/module-types)                          |
| <span id="minification"></span>Minify the output                                | [`output.minify`](/reference/OutputOptions.minify)               |
| <span id="manual-code-splitting"></span>Group related dependencies in one chunk | [`output.codeSplitting.groups`](/in-depth/manual-code-splitting) |

## Migrate manual chunks

Rolldown accepts the function form of Rollup’s `output.manualChunks`. For an object such as `{ editor: ['marked'] }`, define a [chunk group](/in-depth/manual-code-splitting) that matches the resolved package files. Use one chunking API per output. If both are configured, `output.codeSplitting` takes precedence.

## Check the output

Load each entry using the same runtime and import style your consumers use. If a default import from a compiled CommonJS package has an unexpected shape, check [CommonJS interop](/in-depth/bundling-cjs#ambiguous-default-import-from-cjs-modules).

Test plugins that keep state across outputs or watch rebuilds. Each output gets its own build hooks. Watch rebuilds do not rerun the `options` hook. See [plugin compatibility](/apis/plugin-api).
