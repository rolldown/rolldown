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
): ModuleInfo {
  const id = info.id;
  // Read from Rust on first access and kept, so repeated reads give the same array. Rollup's
  // `ModuleInfo` uses getters for these too; the setters keep them writable.
  let importers: string[] | undefined;
  let dynamicImporters: string[] | undefined;
  let importedIds: string[] | undefined;
  let dynamicallyImportedIds: string[] | undefined;
  let exports: string[] | undefined;
  let isEntry: boolean | undefined;
  let inputFormat: ModuleInfo['inputFormat'] | undefined;
  return {
    get ast() {
      return unsupported('ModuleInfo#ast');
    },
    get code() {
      return info.code;
    },
    id,
    get importers() {
      return (importers ??= info.importers);
    },
    set importers(value) {
      importers = value;
    },
    get dynamicImporters() {
      return (dynamicImporters ??= info.dynamicImporters);
    },
    set dynamicImporters(value) {
      dynamicImporters = value;
    },
    get importedIds() {
      return (importedIds ??= info.importedIds);
    },
    set importedIds(value) {
      importedIds = value;
    },
    get dynamicallyImportedIds() {
      return (dynamicallyImportedIds ??= info.dynamicallyImportedIds);
    },
    set dynamicallyImportedIds(value) {
      dynamicallyImportedIds = value;
    },
    get exports() {
      return (exports ??= info.exports);
    },
    set exports(value) {
      exports = value;
    },
    get isEntry() {
      return (isEntry ??= info.isEntry);
    },
    set isEntry(value) {
      isEntry = value;
    },
    get inputFormat() {
      return (inputFormat ??= info.inputFormat);
    },
    set inputFormat(value) {
      inputFormat = value;
    },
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
