Choose the runtime that will load the bundle. The default is `'node'` for CommonJS output and `'browser'` for other formats. You can set the platform and format independently, for example to emit ES modules for Node.

| Platform    | Additional default export conditions | Default `resolve.mainFields`    |
| ----------- | ------------------------------------ | ------------------------------- |
| `'browser'` | `browser`, `module`                  | `['browser', 'module', 'main']` |
| `'node'`    | `node`, `module`                     | `['main', 'module']`            |
| `'neutral'` | None                                 | `[]`                            |

All platforms also match `default` and select `import` or `require` according to how the dependency is loaded. Setting [`resolve.conditionNames`](/reference/InputOptions.resolve#conditionnames) replaces the optional `module` condition. Platform and import-kind conditions still apply.

Node builds leave Node built-ins external. Browser builds require browser implementations for any Node APIs they use. On the browser platform, Rolldown defines `process.env.NODE_ENV` as `'production'` when `output.minify` is `true` or an options object, and as `'development'` otherwise. An explicit [`transform.define`](/reference/InputOptions.transform#define) for that key takes precedence.
