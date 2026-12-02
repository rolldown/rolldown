# Sharing Plugin Data

Use resolver options for information about one request. Use module metadata for information that another hook will need later in the build.

## Custom resolver options

A plugin calling `this.resolve` can pass a namespaced `custom` option. The receiving resolver can use it without changing the import specifier that other plugins see.

```js
// Inside an async hook that needs the preview version:
const preview = await this.resolve('notes-theme', undefined, {
  custom: { 'notes-theme': { preview: true } },
});
```

```js
// In the notes-theme plugin:
resolveId(source, importer, { custom }) {
  if (source === 'notes-theme' && custom?.['notes-theme']?.preview) {
    return '\0virtual:notes/preview-theme';
  }
}
```

The theme plugin would supply the virtual module in `load`. If another resolver handles the request, it can ignore the custom option.

## Share module metadata {#custom-module-meta-data}

Return JSON-serializable `meta` from `resolveId`, `load`, or `transform`. Namespace it using the plugin name. Other plugins can read it with `this.getModuleInfo(id)`.

```js
// Return from the load hook of a plugin that provides note templates.
return {
  code: JSON.stringify({ title: 'Untitled' }),
  moduleType: 'json',
  meta: { 'notes-template': { kind: 'starter' } },
};
```

A manifest plugin can now identify starter notes without parsing the generated JavaScript. For example, `this.getModuleInfo(id)?.meta['notes-template']?.kind` returns `'starter'` for this module.

## Expose a plugin API

Use the plugin object’s `api` property when two plugins need to call each other directly. A consumer can find a plugin by `name` in the normalized options and check that the expected API exists. If that plugin is required, report the missing dependency with `this.error()`.

For information displayed by tools, return a `description` alongside generated module code. The plugin’s own [`meta`](/reference/Interface.PluginMeta) can identify its package name, version, and purpose.
