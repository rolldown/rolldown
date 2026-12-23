// The workerd bundle aliases `src/utils/notify.ts` to this stub: its watchers import `node:fs` and
// `node:events`, and this build has no `node:` imports and no file system to watch.
import type * as Notify from '../utils/notify';

function unsupported(): never {
  throw new Error('@rolldown/workerd cannot watch files because it has no file system');
}

export const FSWatcher = unsupported as unknown as typeof Notify.FSWatcher;
export const Watcher = unsupported as unknown as typeof Notify.Watcher;
export const watch: typeof Notify.watch = unsupported;
export const chokidar: typeof Notify.chokidar = { FSWatcher, watch: unsupported };
