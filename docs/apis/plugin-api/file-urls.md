# Emitting Files

Use `this.emitFile` when a plugin needs to produce an asset or an additional entry chunk. It returns a reference ID immediately. Rolldown chooses the final file name when it renders the output, including any configured content hash.

## Reference a generated asset

This plugin exposes a sample note’s download URL through a virtual module.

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
      const url = `import.meta.ROLLDOWN_FILE_URL_${reference}`;
      return `export default ${url};`;
    },
  };
}
```

Add `sampleNote()` to [`plugins`](/reference/InputOptions.plugins).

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

A URL ID lets `resolveFileUrl` return different URLs for the same emitted file.
Append it to the reference. For example, `import.meta.ROLLDOWN_FILE_URL_referenceId_download` passes `'download'` as `urlId`.
The suffix is experimental and accepts ASCII letters, digits, `_`, and `$`.
The default resolver ignores it.
The Rollup-compatible prefix has no URL ID.
