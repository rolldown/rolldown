# Sharing Plugin Data

Use `custom` for one resolution request and `meta` for information that should travel with a module.

## Custom resolver options

A plugin can ask for a preview theme without changing the specifier other resolvers see. From an async hook on the requesting plugin, pass an option under the receiving plugin’s name.

```js
const resolved = await this.resolve('notes-theme', undefined, {
  custom: { 'notes-theme': { preview: true } },
});
```

The `notes-theme` plugin reads that option in `resolveId`.

```js [preview-theme.mjs]
export function previewTheme() {
  const id = '\0virtual:notes/preview-theme';
  return {
    name: 'notes-theme',
    resolveId(source, importer, { custom }) {
      if (source !== 'notes-theme') return;
      if (custom?.['notes-theme']?.preview) return id;
    },
    load(source) {
      if (source !== id) return;
      return "export const background = 'lavender';";
    },
  };
}
```

With `previewTheme()` installed, `resolved.id` is the virtual ID. Ordinary imports of `notes-theme` still use package resolution. To inspect the returned module’s code, call [`this.load`](/reference/Interface.PluginContext#load) from a `transform` hook.

## Share module metadata {#custom-module-meta-data}

Return JSON-serializable `meta` from `resolveId`, `load`, or `transform`.

```js
return {
  code: JSON.stringify({ title: 'Untitled' }),
  moduleType: 'json',
  meta: { 'notes-template': { kind: 'starter' } },
};
```

In `generateBundle`, a second plugin can read `this.getModuleInfo(id)?.meta['notes-template']?.kind` for any module ID and find the starter note without parsing its code.

Rolldown merges `meta` one level deep. A later hook replaces the value of each top-level key it returns.
If `load` returns `{ 'notes-template': { kind: 'starter' }, 'notes-sync': true }` and `transform` returns `{ 'notes-template': { title: 'Untitled' } }`, the result keeps `'notes-sync'` and replaces the object that contained `kind`.

<span id="describe-modules-for-tools"></span>`ModuleOptions` and [`PluginMeta`](/reference/Interface.PluginMeta) also have a `description` field for a short summary, such as what a virtual module is for, but Rolldown does not read it yet.

## Expose a plugin API

For direct calls between plugins, expose methods on the plugin object’s `api` property. Look up the provider by `name` in the normalized options. Call `this.error()` if a required method is missing.
