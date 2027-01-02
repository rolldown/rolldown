# Using Plugins

Add a plugin to [`plugins`](/reference/InputOptions.plugins) in your configuration. Plugins can come from Rolldown, a package, or a local module. Most Rollup plugins work with Rolldown.

For example, install `@rollup/plugin-yaml` if the app reads notes metadata from YAML.

```sh
npm install -D @rollup/plugin-yaml
```

```ts [rolldown.config.ts]
import yaml from '@rollup/plugin-yaml';
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  plugins: [yaml()],
});
```

A module can now `import metadata from './notes.yaml'` and read the parsed data. JSON, TypeScript, JSX, and [text imports](/in-depth/module-types) already have built-in support.

| Built-in plugin                                | When to use it                                                       |
| ---------------------------------------------- | -------------------------------------------------------------------- |
| [Replace](./replace)                           | Substitute text, including placeholders inside strings.              |
| [Inject](./inject)                             | Supply an import for an undeclared name in selected files.           |
| [ESM external require](./esm-external-require) | Convert specific external `require()` calls into ES imports.         |
| [Bundle analyzer](./bundle-analyzer)           | Emit a machine-readable or Markdown inventory of chunks and modules. |

Use the [plugin registry](https://registry.vite.dev/plugins) to find community plugins, or [write a plugin](/apis/plugin-api) for a project-specific module format or build step.
