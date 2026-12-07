import type { BindingModuleInfo, BindingPluginContext } from '../binding.cjs';
import type { JsModuleOptions } from '../plugin/plugin-context-data';
import type { ModuleInfo } from '../types/module-info';
import { unsupported } from './misc';

/**
 * The binding calls behind `ModuleInfo.moduleSideEffects`. Only Rust keeps the value.
 * `setModuleSideEffects` ignores a write after `buildEnd`, and returns `true` for the first one
 * in a build.
 */
export type ModuleSideEffectsAccess = Pick<
  BindingPluginContext,
  'getModuleSideEffects' | 'setModuleSideEffects'
>;

/** `treeshake.moduleSideEffects` when it is a function. */
export type ModuleSideEffectsOptionFn = (id: string, external: boolean) => boolean | undefined;

export function transformModuleInfo(
  info: BindingModuleInfo,
  option: JsModuleOptions,
  access: ModuleSideEffectsAccess,
  callOption: ModuleSideEffectsOptionFn | undefined,
  warnWriteAfterBuildEnd: (moduleId: string) => void,
  recordingContext?: BindingPluginContext,
): ModuleInfo {
  const id = info.id;
  return {
    get ast() {
      return unsupported('ModuleInfo#ast');
    },
    get code() {
      return info.code;
    },
    get description() {
      // The cache records the load result of this module only. See internal-docs/persistent-cache/implementation.md.
      if (recordingContext && recordingContext.cacheModuleId() !== id) {
        recordingContext.markNotCacheable(
          `\`description\` of \`${id}\` was read through \`this.getModuleInfo\``,
        );
      }
      return info.description ?? undefined;
    },
    set description(value: ModuleInfo['description']) {
      // A plugin can override the description on its own ModuleInfo snapshot.
      Object.defineProperty(this, 'description', {
        value,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    },
    id,
    importers: info.importers,
    dynamicImporters: info.dynamicImporters,
    importedIds: info.importedIds,
    dynamicallyImportedIds: info.dynamicallyImportedIds,
    exports: info.exports,
    isEntry: info.isEntry,
    inputFormat: info.inputFormat,
    meta: option.meta,
    // Each read asks Rust, so an info object that a plugin keeps stays current.
    get moduleSideEffects() {
      return access.getModuleSideEffects(id, callOption);
    },
    set moduleSideEffects(value: ModuleInfo['moduleSideEffects']) {
      // Tree shaking has used the values after `buildEnd`, so Rust ignores a later write.
      if (access.setModuleSideEffects(id, value, callOption)) {
        warnWriteAfterBuildEnd(id);
      }
    },
  };
}
