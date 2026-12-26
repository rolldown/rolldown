// The workerd bundle aliases `src/utils/notify.ts` to this stub. The binding has no file watcher, and
// the real module imports `node:fs` and `node:events`, which workerd and web pages do not have.
import type * as Notify from '../utils/notify';

function unsupported(): never {
  throw new Error('@rolldown/workerd cannot watch files');
}

export const FSWatcher = unsupported as unknown as typeof Notify.FSWatcher;
export const Watcher = unsupported as unknown as typeof Notify.Watcher;
export const watch: typeof Notify.watch = unsupported;
export const chokidar: typeof Notify.chokidar = { FSWatcher, watch: unsupported };
