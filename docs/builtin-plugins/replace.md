# Replacing Text

Use `replacePlugin` when a placeholder appears in source text, including inside a string. For global identifiers and expressions such as `process.env.NODE_ENV`, use [`transform.define`](/guide/transforms#replace-a-build-time-constant).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { replacePlugin } from 'rolldown/plugins';

const values = { BUILD_CHANNEL: 'preview' };

export default defineConfig({
  input: 'src/main.ts',
  plugins: [replacePlugin(values, { sourcemap: true })],
});
```

```ts [src/main.ts]
console.log('Notes (BUILD_CHANNEL)');
```

The built app prints `Notes (preview)`. The plugin’s `sourcemap: true` option generates mappings for that edit. Replacement values are source text. If you replace a standalone identifier with a string literal, use `JSON.stringify(value)` to include the quotes.

## Control what matches

Keys are tried longest first.
The default delimiters are `['\\b', '\\b(?!\\.)']`.
They match word boundaries and skip a key immediately followed by a dot.
To match a placeholder that isn’t a whole word, such as `%CHANNEL%`, use all of it as the key and set both delimiters to an empty string.

```js
replacePlugin({ '%CHANNEL%': 'preview' }, { delimiters: ['', ''] });
```

`preventAssignment` defaults to `false`.
Set it to `true` to skip matches directly after a `const`, `let`, or `var` keyword or before a plain `=`.
The plugin still replaces `DEBUG` in `let x, DEBUG;` and `DEBUG += 1`.
When a replacement must respect JavaScript bindings, use [`transform.define`](/reference/InputOptions.transform#define).
`objectGuards: true` also replaces `typeof` checks on the parent objects of a dotted key.

## Migrate from Rollup’s replace plugin

Pass values as the first argument and options as the second.
The plugin converts each replacement value to a string when you create it.
Compute any dynamic values at that point. Rollup’s per-module replacement functions are unsupported.
Custom delimiters stay in the output. Rollup’s plugin removes them.
