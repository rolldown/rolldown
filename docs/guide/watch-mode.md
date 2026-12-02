# Watch Mode

Run `npx rolldown -c --watch` to write an initial bundle and rebuild when an imported file changes. Use the experimental JavaScript watcher when another tool needs to react to a completed build.

## Listen for a rebuild

```js [watch.mjs]
import { watch } from 'rolldown';

const watcher = watch({
  input: 'src/main.ts',
  output: { dir: 'dist' },
});

watcher.on('event', async (event) => {
  if (event.code === 'BUNDLE_END') {
    console.log(`Built ${event.output.join(', ')} in ${event.duration} ms`);
    await event.result.close();
  } else if (event.code === 'ERROR') {
    console.error(event.error);
    await event.result.close();
  }
});

process.once('SIGINT', () => watcher.close());
```

Run `node watch.mjs` and edit an imported file. Closing a build result lets plugins release that build’s resources. Closing the watcher stops future builds. Use the `change` event when you need the changed file’s ID and whether it was created, updated, or deleted.

## Watch generated files

If a generator rewrites several imported files in succession, give it time to finish. Rolldown waits until no further change arrives during `buildDelay` before rebuilding.

```ts
export default {
  input: 'src/main.ts',
  watch: { buildDelay: 200, clearScreen: false },
};
```

`watch.include` and `watch.exclude` filter files in the module graph. A plugin that reads an additional template or data file should register it with [`this.addWatchFile`](/reference/Interface.PluginContext#addwatchfile).

## Watch a mounted directory

If your editor and build run on opposite sides of a container or WSL filesystem boundary, native change events may never reach the build. Use `watch: { watcher: { usePolling: true, pollInterval: 250 } }` to check for changes every 250 ms. Polling uses more CPU. [Watch options](/reference/InputOptions.watch)
