import { VERSION } from '../constants';
import { getCodeFrame } from '../utils/code-frame';
import { locate } from './locate-character';
import type { RolldownLog } from './logging';

const INVALID_LOG_POSITION = 'INVALID_LOG_POSITION',
  PLUGIN_ERROR = 'PLUGIN_ERROR',
  INPUT_HOOK_IN_OUTPUT_PLUGIN = 'INPUT_HOOK_IN_OUTPUT_PLUGIN',
  CYCLE_LOADING = 'CYCLE_LOADING',
  MISSING_CODE_SPLITTING_GROUP_DEBUG_NAME = 'MISSING_CODE_SPLITTING_GROUP_DEBUG_NAME',
  MODULE_SIDE_EFFECTS_WRITE_AFTER_BUILD_END = 'MODULE_SIDE_EFFECTS_WRITE_AFTER_BUILD_END',
  PARSE_ERROR = 'PARSE_ERROR',
  NO_FS_IN_BROWSER = 'NO_FS_IN_BROWSER',
  BUILTIN_PLUGIN_VERSION_MISMATCH = 'BUILTIN_PLUGIN_VERSION_MISMATCH',
  DEPRECATED_FEATURE = 'DEPRECATED_FEATURE',
  INVALID_OPTION = 'INVALID_OPTION',
  PERSISTENT_CACHE_UNSAVABLE_META = 'PERSISTENT_CACHE_UNSAVABLE_META',
  VALIDATION_ERROR = 'VALIDATION_ERROR';

export function logParseError(message: string, id: string | undefined, pos?: number): RolldownLog {
  return {
    code: PARSE_ERROR,
    id,
    message,
    pos,
  };
}

export function logFailedValidation(message: string): RolldownLog {
  return {
    code: VALIDATION_ERROR,
    message,
  };
}

export function logInvalidLogPosition(pluginName: string): RolldownLog {
  return {
    code: INVALID_LOG_POSITION,
    message: `Plugin "${pluginName}" tried to add a file position to a log or warning. This is only supported in the "transform" hook at the moment and will be ignored.`,
  };
}

export function logInputHookInOutputPlugin(pluginName: string, hookName: string): RolldownLog {
  return {
    code: INPUT_HOOK_IN_OUTPUT_PLUGIN,
    message: `The "${hookName}" hook used by the output plugin ${pluginName} is a build time hook and will not be run for that plugin. Either this plugin cannot be used as an output plugin, or it should have an option to configure it as an output plugin.`,
  };
}

export function logBuiltinPluginVersionMismatch(pluginName: string, version: string): RolldownLog {
  return {
    code: BUILTIN_PLUGIN_VERSION_MISMATCH,
    message: `Built-in plugin "${pluginName}" was created by rolldown ${version}, but this build runs on rolldown ${VERSION}. A built-in plugin only works with the rolldown version that created it. Make sure only one version of rolldown is installed.`,
  };
}

export function logDeprecation(message: string): RolldownLog {
  return {
    code: DEPRECATED_FEATURE,
    message,
  };
}

export function logIgnoredOption(option: string, reason: string): RolldownLog {
  return {
    code: INVALID_OPTION,
    message: `\`${option}\` option is ignored because ${reason}.`,
  };
}

export function logCycleLoading(pluginName: string, moduleId: string): RolldownLog {
  return {
    code: CYCLE_LOADING,
    message: `Found the module "${moduleId}" cycle loading at ${pluginName} plugin, it maybe blocking fetching modules.`,
  };
}

export function logMissingCodeSplittingGroupDebugName(groupPath: string): RolldownLog {
  return {
    code: MISSING_CODE_SPLITTING_GROUP_DEBUG_NAME,
    message: `\`${groupPath}.name\` is a function. Set \`${groupPath}.debugName\` so the bundler timing report can identify this group.`,
  };
}

/** The same log as `log_module_side_effects_write_after_build_end` in Rust. */
export function logModuleSideEffectsWriteAfterBuildEnd(moduleId: string): RolldownLog {
  return {
    code: MODULE_SIDE_EFFECTS_WRITE_AFTER_BUILD_END,
    id: moduleId,
    message: `A write to \`moduleSideEffects\` of "${moduleId}" after the \`buildEnd\` hook was ignored, because tree shaking has already used the value. Rolldown warns only about the first such write in a build.`,
  };
}

export function logPersistentCacheUnsavableMeta(
  pluginName: string,
  hookName: string,
  moduleId: string,
): RolldownLog {
  return {
    code: PERSISTENT_CACHE_UNSAVABLE_META,
    plugin: pluginName,
    hook: hookName,
    id: moduleId,
    message:
      `The "${hookName}" hook of the plugin "${pluginName}" returned a \`meta\` value that the persistent cache cannot save. ` +
      `The first module with this problem is "${moduleId}". Rolldown saves no result for such a module, so its hooks run again in every build. ` +
      `The cache saves \`meta\` as JSON. Use only strings, finite numbers, booleans, \`null\`, arrays and plain objects. ` +
      `For example, use an array in place of a \`Set\`.`,
  };
}

export function logNoFileSystemInBrowser(method: string): RolldownLog {
  return {
    code: NO_FS_IN_BROWSER,
    message: `Cannot access the file system (via "${method}") when using the browser build of Rolldown.`,
  };
}

export function logPluginError(
  error: Omit<RolldownLog, 'code'> & { code?: unknown },
  plugin: string,
  { hook, id }: { hook?: string; id?: string } = {},
): RolldownLog {
  try {
    const code = error.code;
    if (
      !error.pluginCode &&
      code != null &&
      (typeof code !== 'string' || !code.startsWith('PLUGIN_'))
    ) {
      error.pluginCode = code;
    }
    error.code = PLUGIN_ERROR;
    error.plugin = plugin;
    if (hook) {
      error.hook = hook;
    }
    if (id) {
      error.id = id;
    }
    // eslint-disable-next-line no-unused-vars
  } catch (_) {
    // Ignore error, maybe the error can't be assigned.
  } finally {
    // eslint-disable-next-line no-unsafe-finally
    return error as RolldownLog;
  }
}

export function error(base: Error | RolldownLog): never {
  if (!(base instanceof Error)) {
    base = Object.assign(new Error(base.message), base);
    Object.defineProperty(base, 'name', {
      value: 'RolldownError',
      writable: true,
    });
  }
  throw base;
}

export function augmentCodeLocation(
  properties: RolldownLog,
  pos: number | { column: number; line: number },
  source: string,
  id: string,
): void {
  if (typeof pos === 'object') {
    const { line, column } = pos;
    properties.loc = { column, file: id, line };
  } else {
    properties.pos = pos;
    const location = locate(source, pos, { offsetLine: 1 });
    if (!location) {
      return;
    }
    const { line, column } = location;
    properties.loc = { column, file: id, line };
  }

  if (properties.frame === undefined) {
    const { line, column } = properties.loc;
    properties.frame = getCodeFrame(source, line, column);
  }
}
