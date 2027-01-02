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

const kModuleInfoState: unique symbol = Symbol('__module_info_state__');

interface ModuleInfoState {
  info: BindingModuleInfo;
  id: string;
  access: ModuleSideEffectsAccess;
  callOption: ModuleSideEffectsOptionFn | undefined;
  warnWriteAfterBuildEnd: (moduleId: string) => void;
}

const MODULE_INFO_AST_DESC: PropertyDescriptor = {
  get(): ModuleInfo['ast'] {
    return unsupported('ModuleInfo#ast');
  },
  enumerable: true,
  configurable: true,
};

const MODULE_INFO_CODE_DESC: PropertyDescriptor = {
  get(this: { [kModuleInfoState]: ModuleInfoState }): ModuleInfo['code'] {
    return this[kModuleInfoState].info.code;
  },
  enumerable: true,
  configurable: true,
};

// Each read asks Rust, so an info object that a plugin keeps stays current.
const MODULE_INFO_SIDE_EFFECTS_DESC: PropertyDescriptor = {
  get(this: { [kModuleInfoState]: ModuleInfoState }): ModuleInfo['moduleSideEffects'] {
    const state = this[kModuleInfoState];
    return state.access.getModuleSideEffects(state.id, state.callOption);
  },
  set(this: { [kModuleInfoState]: ModuleInfoState }, value: ModuleInfo['moduleSideEffects']): void {
    const state = this[kModuleInfoState];
    // Tree shaking has used the values after `buildEnd`, so Rust ignores a later write.
    if (state.access.setModuleSideEffects(state.id, value, state.callOption)) {
      state.warnWriteAfterBuildEnd(state.id);
    }
  },
  enumerable: true,
  configurable: true,
};

export function transformModuleInfo(
  info: BindingModuleInfo,
  option: JsModuleOptions,
  access: ModuleSideEffectsAccess,
  callOption: ModuleSideEffectsOptionFn | undefined,
  warnWriteAfterBuildEnd: (moduleId: string) => void,
): ModuleInfo {
  const id = info.id;
  const state: ModuleInfoState = {
    info,
    id,
    access,
    callOption,
    warnWriteAfterBuildEnd,
  };
  const obj = {};
  Object.defineProperty(obj, kModuleInfoState, {
    value: state,
    configurable: true,
  });
  Object.defineProperty(obj, 'ast', MODULE_INFO_AST_DESC);
  Object.defineProperty(obj, 'code', MODULE_INFO_CODE_DESC);
  Object.assign(obj, {
    id,
    importers: info.importers,
    dynamicImporters: info.dynamicImporters,
    importedIds: info.importedIds,
    dynamicallyImportedIds: info.dynamicallyImportedIds,
    exports: info.exports,
    isEntry: info.isEntry,
    inputFormat: info.inputFormat,
    meta: option.meta,
  } satisfies Omit<ModuleInfo, 'ast' | 'code' | 'moduleSideEffects'>);
  Object.defineProperty(obj, 'moduleSideEffects', MODULE_INFO_SIDE_EFFECTS_DESC);
  return obj as ModuleInfo;
}
