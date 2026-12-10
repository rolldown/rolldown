import type {
  BindingEsmExternalRequirePluginConfig,
  BindingIsolatedDeclarationPluginConfig,
  BindingViteBuildImportAnalysisPluginConfig,
  BindingViteDynamicImportVarsPluginConfig,
  BindingViteImportGlobPluginConfig,
  BindingViteJsonPluginConfig,
  BindingViteModulePreloadPolyfillPluginConfig,
  BindingViteReactRefreshWrapperPluginConfig,
  BindingViteReporterPluginConfig,
  BindingViteResolvePluginConfig,
} from '../binding.cjs';
import { logger } from '../cli/logger';
import type { StringOrRegExp } from '../types/utils';
import { normalizedStringOrRegex } from '../utils/normalize-string-or-regex';
import { BuiltinPlugin, makeBuiltinPluginCallable } from './utils';

export function viteModulePreloadPolyfillPlugin(
  config?: BindingViteModulePreloadPolyfillPluginConfig,
): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-module-preload-polyfill', config);
}

type DynamicImportVarsPluginConfig = Omit<
  BindingViteDynamicImportVarsPluginConfig,
  'include' | 'exclude'
> & {
  include?: StringOrRegExp | StringOrRegExp[];
  exclude?: StringOrRegExp | StringOrRegExp[];
};

export function viteDynamicImportVarsPlugin(config?: DynamicImportVarsPluginConfig): BuiltinPlugin {
  if (config) {
    config.include = normalizedStringOrRegex(config.include);
    config.exclude = normalizedStringOrRegex(config.exclude);
  }
  return new BuiltinPlugin('builtin:vite-dynamic-import-vars', config);
}

export function viteImportGlobPlugin(config?: BindingViteImportGlobPluginConfig): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-import-glob', config);
}

export function viteReporterPlugin(config: BindingViteReporterPluginConfig): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-reporter', config);
}

export function viteLoadFallbackPlugin(): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-load-fallback');
}

export function viteJsonPlugin(config: BindingViteJsonPluginConfig): BuiltinPlugin {
  const builtinPlugin = new BuiltinPlugin('builtin:vite-json', config);
  return makeBuiltinPluginCallable(builtinPlugin);
}

export function viteBuildImportAnalysisPlugin(
  config: BindingViteBuildImportAnalysisPluginConfig,
): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-build-import-analysis', config);
}

export function viteResolvePlugin(
  config: Omit<BindingViteResolvePluginConfig, 'yarnPnp'>,
): BuiltinPlugin {
  const builtinPlugin = new BuiltinPlugin('builtin:vite-resolve', {
    ...config,
    // process is undefined for browser build
    yarnPnp: typeof process === 'object' && !!process.versions?.pnp,
  });
  return makeBuiltinPluginCallable(builtinPlugin);
}

/**
 * @deprecated Use {@link https://github.com/sxzz/rolldown-plugin-dts | rolldown-plugin-dts} instead.
 * This plugin will be removed in a future minor release.
 */
export function isolatedDeclarationPlugin(
  config?: BindingIsolatedDeclarationPluginConfig,
): BuiltinPlugin {
  logger.warn(
    '`isolatedDeclarationPlugin` is deprecated, please use `rolldown-plugin-dts` (https://github.com/sxzz/rolldown-plugin-dts) instead.',
  );
  return new BuiltinPlugin('builtin:isolated-declaration', config);
}

export function viteWebWorkerPostPlugin(): BuiltinPlugin {
  return new BuiltinPlugin('builtin:vite-web-worker-post');
}

/**
 * A plugin that converts CommonJS require() calls for external dependencies into ESM import statements.
 *
 * @see https://rolldown.rs/builtin-plugins/esm-external-require
 * @category Builtin Plugins
 * @since 1.0.0-beta.48
 */
export function esmExternalRequirePlugin(
  config?: BindingEsmExternalRequirePluginConfig,
): BuiltinPlugin {
  const plugin = new BuiltinPlugin('builtin:esm-external-require', config);
  // For Vite: ensure this plugin runs before other `resolveId.meta.order: 'pre'` plugins
  plugin.enforce = 'pre';
  return plugin;
}

type ViteReactRefreshWrapperPluginConfig = Omit<
  BindingViteReactRefreshWrapperPluginConfig,
  'include' | 'exclude'
> & {
  include?: StringOrRegExp | StringOrRegExp[];
  exclude?: StringOrRegExp | StringOrRegExp[];
};

/**
 * This plugin should not be used for Rolldown.
 */
export function oxcRuntimePlugin(): BuiltinPlugin {
  const builtinPlugin = new BuiltinPlugin('builtin:oxc-runtime');
  return makeBuiltinPluginCallable(builtinPlugin);
}

export function viteReactRefreshWrapperPlugin(
  config: ViteReactRefreshWrapperPluginConfig,
): BuiltinPlugin {
  if (config) {
    config.include = normalizedStringOrRegex(config.include);
    config.exclude = normalizedStringOrRegex(config.exclude);
  }
  const builtinPlugin = new BuiltinPlugin('builtin:vite-react-refresh-wrapper', config);
  return makeBuiltinPluginCallable(builtinPlugin);
}
