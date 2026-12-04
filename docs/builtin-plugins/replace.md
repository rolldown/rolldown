# Replacing Text

Use `replacePlugin` when a placeholder appears in source text, including inside a string. For global identifiers and expressions such as `process.env.NODE_ENV`, use [`transform.define`](/guide/transforms#replace-a-build-time-constant).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { replacePlugin } from 'rolldown/plugins';

export default defineConfig({
  input: 'src/main.ts',
  plugins: [replacePlugin({ BUILD_CHANNEL: 'preview' }, { sourcemap: true })],
});
```

```ts [src/main.ts]
console.log('Notes (BUILD_CHANNEL)');
```

The built app prints `Notes (preview)`. The plugin’s `sourcemap: true` option generates mappings for that edit. Replacement values are source text. If you replace a standalone identifier with a string literal, use `JSON.stringify(value)` to include the quotes.

## Control what matches

Keys are tried longest first. The default delimiters match word boundaries and skip a key immediately followed by a dot. To match a custom placeholder such as `__CHANNEL__`, set the delimiters explicitly.

```js
replacePlugin({ CHANNEL: 'preview' }, { delimiters: ['__', '__'] });
```

`preventAssignment: true` skips variable declarations and matches followed by a simple assignment such as `DEBUG = false`. The plugin works on text, so use [`transform.define`](/reference/InputOptions.transform#define) when a replacement must respect JavaScript bindings. `objectGuards: true` also replaces `typeof` checks on the parent objects of a dotted key.

## Migrate from Rollup’s replace plugin

Pass values as the first argument and options as the second. Compute dynamic values when constructing the plugin. The built-in plugin takes static values and applies them across modules.
