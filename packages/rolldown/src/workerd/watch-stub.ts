// The workerd bundle aliases `src/api/watch/index.ts` to this stub. The binding has no file watcher,
// so the real `watch()` would never rebuild.
import type { watch as rolldownWatch } from '../api/watch';

export const watch: typeof rolldownWatch = () => {
  throw new Error('@rolldown/workerd has no watch mode');
};
