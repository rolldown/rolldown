Choose the runtime that will load the bundle.
ES module output defaults to `'browser'`. Set `platform: 'node'` for ES modules that run in Node.

| Platform    | Additional default export conditions | Default `resolve.mainFields`    |
| ----------- | ------------------------------------ | ------------------------------- |
| `'browser'` | `browser`, `module`                  | `['browser', 'module', 'main']` |
| `'node'`    | `node`, `module`                     | `['main', 'module']`            |
| `'neutral'` | None                                 | `[]`                            |

All platforms also match `default` and select `import` or `require` according to how the dependency is loaded. Setting [`resolve.conditionNames`](/reference/InputOptions.resolve#conditionnames) replaces the optional `module` condition. Platform and import-kind conditions still apply.

Node builds leave Node built-ins external.
When browser code depends on Node APIs, use [`@rolldown/plugin-node-polyfills`](https://www.npmjs.com/package/@rolldown/plugin-node-polyfills) to bundle browser implementations.
On the browser platform, Rolldown defines `process.env.NODE_ENV` as `'production'` when `output.minify` is `true` or an options object, and as `'development'` otherwise.
An explicit [`transform.define`](/reference/InputOptions.transform#define) for that key takes precedence.
