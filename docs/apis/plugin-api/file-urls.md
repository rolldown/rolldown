# Emitting Files

Use `this.emitFile` when a plugin needs to produce an asset or an additional entry chunk. It returns a reference ID immediately. Rolldown chooses the final file name when it renders the output, including any configured content hash.

## Reference a generated asset

Suppose the app lets readers download a sample note. The plugin below exposes the sample’s URL through a virtual module.

```js [sample-note.mjs]
export function sampleNote() {
  const id = '\0virtual:notes/sample';
  return {
    name: 'notes-sample',
    resolveId(source) {
      if (source === 'virtual:notes/sample') return id;
    },
    load(resolved) {
      if (resolved !== id) return;
      const reference = this.emitFile({
        type: 'asset',
        name: 'sample.txt',
        source: 'My first note\n',
      });
      return `export default import.meta.ROLLDOWN_FILE_URL_${reference};`;
    },
  };
}
```

Add `sampleNote()` to [`plugins`](/reference/InputOptions.plugins). Put a download link on the page and assign its URL from the virtual module.

```html
<a id="sample" download="sample.txt">Download a sample note</a>
```

```js
import sampleUrl from 'virtual:notes/sample';

document.querySelector('#sample').href = sampleUrl;
```

The default URL expression resolves relative to the output chunk. It works in ES modules and Node CommonJS output. For IIFE or UMD output, provide the base URL or implement [`resolveFileUrl`](/reference/Interface.Plugin#resolvefileurl). Rolldown also accepts the Rollup-compatible `ROLLUP_FILE_URL_` prefix.

## Emit JavaScript as a chunk

Use `this.emitFile({ type: 'chunk', id: resolvedModuleId })` for code that needs bundling, such as a worklet. Its imports join the module graph and can share dependencies with other entries. Reference it with the same file URL syntax. In `generateBundle`, use `this.getFileName(reference)` if the plugin needs the output name itself.

## Pass a URL ID {#passing-a-urlid}

A plugin can emit multiple kinds of reference to the same file. Append `_download` to a Rolldown file URL reference, for example `import.meta.ROLLDOWN_FILE_URL_referenceId_download`, and check `urlId === 'download'` inside `resolveFileUrl`. The suffix is experimental and accepts ASCII letters, digits, `_`, and `$`. The default resolver ignores it. The Rollup-compatible prefix has no URL ID.
