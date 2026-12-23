// The `@rolldown/workerd` entry: what `rolldown` exports, and the instance API.
// See internal-docs/workerd-managed-instance/implementation.md.
export * from '../index';
export {
  createInstance,
  withInstance,
  type WorkerdInstanceOptions,
  type WorkerdRolldownInstance,
} from './managed-instance';
export { getDefaultInstance } from './default-instance';
