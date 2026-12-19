import type { BindingReplacePluginConfig } from '../binding.cjs';
import { BuiltinPlugin, makeBuiltinPluginCallable } from './utils';

/**
 * Replaces targeted strings in files while bundling.
 *
 * @example
 * **Basic usage**
 * ```js
 * replacePlugin({
 *   'process.env.NODE_ENV': JSON.stringify('production'),
 *    __buildVersion: 15
 * })
 * ```
 * @example
 * **With options**
 * ```js
 * replacePlugin({
 *   'process.env.NODE_ENV': JSON.stringify('production'),
 *   __buildVersion: 15
 * }, {
 *   preventAssignment: false,
 * })
 * ```
 *
 * @see https://rolldown.rs/builtin-plugins/replace
 * @category Builtin Plugins
 * @since 1.0.0-beta.48
 */
export function replacePlugin(
  values: BindingReplacePluginConfig['values'] = {},
  options: Omit<BindingReplacePluginConfig, 'values'> = {},
): BuiltinPlugin {
  // Convert all values to string during runtime
  Object.keys(values).forEach((key) => {
    const value = values[key];
    if (typeof value !== 'string') {
      values[key] = String(value);
    }
  });

  return makeBuiltinPluginCallable(new BuiltinPlugin('builtin:replace', { ...options, values }));
}
