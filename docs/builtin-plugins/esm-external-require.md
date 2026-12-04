# Converting External Requires

A CommonJS dependency can call `require('react')` inside a bundle you ship as ESM. In a Node build Rolldown can supply `require` with `createRequire`. Use `esmExternalRequirePlugin` when the target expects static ES imports, for example a library that an application will bundle again.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { esmExternalRequirePlugin } from 'rolldown/plugins';

export default defineConfig({
  input: 'src/index.ts',
  plugins: [esmExternalRequirePlugin({ external: ['react', /^node:/] })],
  output: { file: 'dist/index.mjs', format: 'esm' },
});
```

The plugin marks the selected dependencies external and emits imports for them. Configure those dependencies only in the plugin. A top-level [`external`](/reference/InputOptions.external) match runs first and leaves its `require()` untouched. `skipDuplicateCheck` silences the duplicate warning without changing that behavior.

## <span id="check-the-dependency-s-exports">How conversion changes loading and exports</span> {#how-conversion-changes-loading-and-exports}

An ES import loads before the importing module’s body runs. It can also select a package’s `import` condition, which may expose a different entry from `require`. Check dependencies that run initialization code or export a callable value.

When the imported namespace has its own `'module.exports'` export, the plugin uses that value. Otherwise it supplies a copy of the namespace. A default export alone can therefore give the caller an object with a `default` property. [Bundling CommonJS](/in-depth/bundling-cjs)
