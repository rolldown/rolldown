# Watch Mode

::: info About this page
- **Read this page when** you want a new build each time you save a file, or want your own script to run after each rebuild.
:::

Run `npx rolldown -c --watch` to build once and rebuild on changes. Use the experimental `watch()` API to react to a build from your own script.
To use different options while watching, such as source maps instead of minified output, see [Configuring a Build](./configuration#choose-options-for-watch-mode).

## Listen for a rebuild

The watcher that `watch()` returns calls your `event` listener when a build starts, finishes, or fails.

```js [watch.mjs]
import { watch } from 'rolldown';

const watcher = watch({
  input: 'src/main.ts',
  output: { dir: 'dist' },
});

watcher.on('event', async (event) => {
  if (event.code === 'BUNDLE_END') {
    const files = event.output.join(', ');
    console.log(`Built ${files} in ${event.duration} ms`);
    await event.result.close();
  } else if (event.code === 'ERROR') {
    console.error(event.error);
    await event.result.close();
  }
});

process.once('SIGINT', () => watcher.close());
```

Run `node watch.mjs`, edit an imported file, and look for a second build time. Close each result to release plugin resources. Press Ctrl+C to close the watcher. To identify individual file changes, listen for `change`.

## <span id="watch-generated-files">Wait for a batch of file changes</span> {#wait-for-a-batch-of-file-changes}

Rebuilding right after the first of several related changes can produce a broken intermediate build.
If a generator updates several imported files together, set [`watch.buildDelay`](/reference/InputOptions.watch#builddelay). Here the rebuild starts after 200 ms without another change.

```ts
export default {
  input: 'src/main.ts',
  watch: { buildDelay: 200, clearScreen: false },
};
```

## Choose which files trigger a rebuild

By default, a change to any file in the module graph starts a rebuild.
[`watch.include`](/reference/InputOptions.watch#include) and [`watch.exclude`](/reference/InputOptions.watch#exclude) filter files in the module graph. A plugin that reads an additional template or data file should register it with [`this.addWatchFile`](/reference/Interface.PluginContext#addwatchfile).

## <span id="watch-a-mounted-directory">Use polling on a mounted filesystem</span> {#use-polling-on-a-mounted-filesystem}

If changes on a container mount or WSL filesystem go unnoticed, try [`watch: { watcher: { usePolling: true, pollInterval: 250 } }`](/reference/Interface.WatcherFileWatcherOptions#usepolling). Polling every 250 ms uses more CPU than native file events. [Watch options](/reference/InputOptions.watch)
