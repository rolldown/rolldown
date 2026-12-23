// The `@rolldown/workerd` entry: what `rolldown` exports, and the instance API.
// See internal-docs/workerd-managed-instance/implementation.md.
import type { watch as rolldownWatch } from '../index';

export * from '../index';
export {
  createInstance,
  withInstance,
  type WorkerdInstanceOptions,
  type WorkerdRolldownInstance,
} from './managed-instance';
export { getDefaultInstance } from './default-instance';

/** Replaces the `watch` of `rolldown`, which would never emit an event here. */
export const watch: typeof rolldownWatch = () => {
  throw new Error('@rolldown/workerd has no watch mode because it has no file system');
};
