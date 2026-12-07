import { name, version } from '../../package.json';

// Source builds use the workspace manifest. Packaged builds use the target package's manifest.
export const rolldownPackage: { name: string; version: string } = import.meta.rolldownPackage ?? {
  name,
  version,
};

/**
 * The version of Rolldown.
 * @example `'1.0.0'`
 *
 * @category Plugin APIs
 */
export const VERSION: string = rolldownPackage.version;
