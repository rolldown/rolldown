# Sharing Plugin Data

Use `custom` for one resolution request and `meta` for information that should travel with a module.

## Custom resolver options

A plugin can ask for a preview theme without changing the specifier other resolvers see. From an async hook on the requesting plugin, pass an option under the receiving plugin’s name.

```js
const resolved = await this.resolve('notes-theme', undefined, {
  custom: { 'notes-theme': { preview: true } },
});
```

The theme plugin can then supply the preview module.

```js [preview-theme.mjs]
export function previewTheme() {
  const id = '\0virtual:notes/preview-theme';
  return {
    name: 'notes-theme',
    resolveId(source, importer, { custom }) {
      if (source === 'notes-theme' && custom?.['notes-theme']?.preview) return id;
    },
    load(source) {
      if (source === id) return "export const background = 'lavender';";
    },
  };
}
```

With `previewTheme()` installed, `resolved.id` is the virtual ID. Ordinary imports of `notes-theme` still use package resolution. To inspect the returned module’s code, call [`this.load`](/reference/Interface.PluginContext#load) from a `transform` hook.

## Share module metadata {#custom-module-meta-data}

Return JSON-serializable `meta` from `resolveId`, `load`, or `transform`. For example, a template loader can mark the starter note in its `load` result.

```js
return {
  code: JSON.stringify({ title: 'Untitled' }),
  moduleType: 'json',
  meta: { 'notes-template': { kind: 'starter' } },
};
```

In `generateBundle`, a second plugin can read `this.getModuleInfo(id)?.meta['notes-template']?.kind` for any module ID and find the starter note without parsing its code.

For descriptions displayed in tools, use the module’s `description` or the plugin’s [`meta`](/reference/Interface.PluginMeta).

## Expose a plugin API

For direct calls between plugins, expose methods on the plugin object’s `api` property. Look up the provider by `name` in the normalized options. Call `this.error()` if a required method is missing.
