import type { ModuleType } from '../index';
import type { MaybeArray } from '../types/utils';
import type { StringOrRegExp } from '../types/utils';

/** @category Plugin APIs */
export type GeneralHookFilter<Value = StringOrRegExp> =
  | MaybeArray<Value>
  | {
      include?: MaybeArray<Value>;
      exclude?: MaybeArray<Value>;
    };

interface FormalModuleTypeFilter {
  include?: ModuleType[];
}

/** @category Plugin APIs */
export type ModuleTypeFilter = ModuleType[] | FormalModuleTypeFilter;

/**
 * A filter to be used to do a pre-test to determine whether the hook should be called.
 *
 * See [Plugin Hook Filters page](https://rolldown.rs/apis/plugin-api/hook-filters) for more details.
 *
 * @category Plugin APIs
 */
export interface HookFilter {
  /**
   * A filter based on the module `id`.
   *
   * If the value is a string, it is treated as a glob pattern.
   * The string type is not available for {@linkcode Plugin.resolveId | resolveId} hook.
   *
   * If the value is a regular expression, it is tested after the `id`'s path separators are normalized to forward slashes (`/`).
   * This keeps the filter portable across operating systems without requiring the regular expression to match both `/` and `\`.
   *
   * With `experimental.importAttributes`, the `id` of a module imported with attributes ends with
   * `?attributes=...`, so a pattern anchored to the end of the `id` does not match it. See
   * [Import Attributes](https://rolldown.rs/in-depth/import-attributes#match-the-extension).
   *
   * @example
   * Include all `id`s that contain `node_modules` in the path.
   * ```js
   * { id: '**'+'/node_modules/**' }
   * ```
   * @example
   * Include all `id`s that contain `node_modules` or `src` in the path.
   * ```js
   * { id: ['**'+'/node_modules/**', '**'+'/src/**'] }
   * ```
   * @example
   * Include all `id`s that start with `http`
   * ```js
   * { id: /^http/ }
   * ```
   * @example
   * Exclude all `id`s that contain `node_modules` in the path.
   * ```js
   * { id: { exclude: '**'+'/node_modules/**' } }
   * ```
   * @example
   * Formal pattern to define includes and excludes.
   * ```js
   * { id : {
   *   include: ['**'+'/foo/**', /bar/],
   *   exclude: ['**'+'/baz/**', /qux/]
   * }}
   * ```
   */
  id?: GeneralHookFilter;
  /**
   * A filter based on the module's `moduleType`.
   *
   * Only available for {@linkcode Plugin.transform | transform} hook.
   */
  moduleType?: ModuleTypeFilter;
  /**
   * A filter based on the code passed to the hook.
   *
   * Available for {@linkcode Plugin.transform | transform},
   * {@linkcode Plugin.renderChunk | renderChunk}, and {@linkcode Plugin.renderBundle | renderBundle}.
   */
  code?: GeneralHookFilter;
}
