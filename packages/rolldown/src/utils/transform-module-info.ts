import type {
  BindingChunkingContext,
  BindingModuleInfoField,
  BindingPluginContext,
} from '../binding.cjs';
import type { JsModuleOptions } from '../plugin/plugin-context-data';
import type { ModuleInfo } from '../types/module-info';
import { unsupported } from './misc';

/**
 * The binding calls behind a `ModuleInfo`. Only Rust keeps its values. `setModuleSideEffects`
 * ignores a write after `buildEnd`, and returns `true` for the first one in a build.
 */
export type ModuleInfoAccess = Pick<
  BindingPluginContext | BindingChunkingContext,
  'getModuleInfoKey' | 'getModuleInfoField' | 'getModuleSideEffects' | 'setModuleSideEffects'
>;

/** `treeshake.moduleSideEffects` when it is a function. */
export type ModuleSideEffectsOptionFn = (id: string, external: boolean) => boolean | undefined;

// The values of `BindingModuleInfoField`, without a read of the binding's enum object. The type
// check fails when a value differs from the enum.
const Field = {
  Code: 0,
  Importers: 1,
  DynamicImporters: 2,
  ImportedIds: 3,
  DynamicallyImportedIds: 4,
  Exports: 5,
  IsEntry: 6,
  InputFormat: 7,
} as const satisfies {
  [K in keyof typeof BindingModuleInfoField]: (typeof BindingModuleInfoField)[K];
};

function read<T>(access: ModuleInfoAccess, key: number, field: number): T {
  return access.getModuleInfoField(key, field as BindingModuleInfoField) as T;
}

/**
 * Each field is read from the build when it is first read, and keeps that value, so a field read
 * during the build stays readable after it. `moduleSideEffects` asks the build on each read, as it
 * can change, and after the build finishes it gives the last value it read.
 */
export function transformModuleInfo(
  access: ModuleInfoAccess,
  // A number, not `id`: on wasm, a string that came from Wasm costs more when it goes back in.
  moduleKey: number,
  id: string,
  option: JsModuleOptions,
  callOption: ModuleSideEffectsOptionFn | undefined,
  warnWriteAfterBuildEnd: (moduleId: string) => void,
): ModuleInfo {
  const values: Partial<Record<number, unknown>> = {};
  const field = <T>(name: number): T =>
    (name in values ? values[name] : (values[name] = read(access, moduleKey, name))) as T;
  let sideEffects: ModuleInfo['moduleSideEffects'] | undefined;
  return {
    get ast() {
      return unsupported('ModuleInfo#ast');
    },
    get code() {
      return field<string | null>(Field.Code);
    },
    id,
    get importers() {
      return field<string[]>(Field.Importers);
    },
    get dynamicImporters() {
      return field<string[]>(Field.DynamicImporters);
    },
    get importedIds() {
      return field<string[]>(Field.ImportedIds);
    },
    get dynamicallyImportedIds() {
      return field<string[]>(Field.DynamicallyImportedIds);
    },
    get exports() {
      return field<string[]>(Field.Exports);
    },
    get isEntry() {
      return field<boolean>(Field.IsEntry);
    },
    get inputFormat() {
      return field<ModuleInfo['inputFormat']>(Field.InputFormat);
    },
    meta: option.meta,
    get moduleSideEffects() {
      try {
        return (sideEffects = access.getModuleSideEffects(id, callOption));
      } catch (error) {
        // The build has finished.
        if (sideEffects !== undefined && (error as { code?: unknown }).code === 'Closing') {
          return sideEffects;
        }
        throw error;
      }
    },
    set moduleSideEffects(value: ModuleInfo['moduleSideEffects']) {
      // Tree shaking has used the values after `buildEnd`, so Rust ignores a later write.
      if (access.setModuleSideEffects(id, value, callOption)) {
        warnWriteAfterBuildEnd(id);
      }
    },
  };
}
