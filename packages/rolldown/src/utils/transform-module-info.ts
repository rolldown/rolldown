import type { BindingModuleInfo, BindingPluginContext } from '../binding.cjs';
import type { JsModuleOptions } from '../plugin/plugin-context-data';
import type { ModuleInfo } from '../types/module-info';
import {
  defineOwnAccessor,
  defineOwnHiddenValue,
  ownAccessor,
  ownGetter,
} from './define-own-property';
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

interface ModuleInfoCarrier {
  readonly [kModuleInfoState]: ModuleInfoState;
}

const MODULE_INFO_AST_DESC = ownGetter(function (): never {
  return unsupported('ModuleInfo#ast');
});

const MODULE_INFO_CODE_DESC = ownGetter(function (this: ModuleInfoCarrier): string | null {
  return this[kModuleInfoState].info.code;
});

// Each read asks Rust, so an info object that a plugin keeps stays current.
const MODULE_INFO_SIDE_EFFECTS_DESC = ownAccessor(
  function (this: ModuleInfoCarrier): ModuleInfo['moduleSideEffects'] {
    const state = this[kModuleInfoState];
    return state.access.getModuleSideEffects(state.id, state.callOption);
  },
  function (this: ModuleInfoCarrier, value: ModuleInfo['moduleSideEffects']): void {
    const state = this[kModuleInfoState];
    // Tree shaking has used the values after `buildEnd`, so Rust ignores a later write.
    if (state.access.setModuleSideEffects(state.id, value, state.callOption)) {
      state.warnWriteAfterBuildEnd(state.id);
    }
  },
);

export function transformModuleInfo(
  info: BindingModuleInfo,
  option: JsModuleOptions,
  access: ModuleSideEffectsAccess,
  callOption: ModuleSideEffectsOptionFn | undefined,
  warnWriteAfterBuildEnd: (moduleId: string) => void,
): ModuleInfo {
  const id = info.id;
  const base: object = {};
  defineOwnHiddenValue(base, kModuleInfoState, {
    info,
    id,
    access,
    callOption,
    warnWriteAfterBuildEnd,
  });
  defineOwnAccessor(base, 'ast', MODULE_INFO_AST_DESC);
  defineOwnAccessor(base, 'code', MODULE_INFO_CODE_DESC);
  const obj = Object.assign(base, {
    id,
    importers: info.importers,
    dynamicImporters: info.dynamicImporters,
    importedIds: info.importedIds,
    dynamicallyImportedIds: info.dynamicallyImportedIds,
    exports: info.exports,
    isEntry: info.isEntry,
    inputFormat: info.inputFormat,
    meta: option.meta,
  });
  defineOwnAccessor(obj, 'moduleSideEffects', MODULE_INFO_SIDE_EFFECTS_DESC);
  return obj;
}
