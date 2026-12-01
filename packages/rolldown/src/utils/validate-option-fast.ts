import { validateOption } from './validator';

const VALID_PLATFORMS = new Set(['browser', 'node', 'neutral']);
const VALID_LOG_LEVELS = new Set(['info', 'debug', 'warn', 'silent']);
const VALID_FORMATS = new Set(['es', 'esm', 'cjs', 'commonjs', 'iife', 'umd', 'module']);
const VALID_EXPORTS = new Set(['auto', 'named', 'default', 'none']);
const VALID_HASH_CHARACTERS = new Set(['base64', 'base36', 'hex']);
const VALID_MODULE_TYPES = new Set([
  'js',
  'jsx',
  'ts',
  'tsx',
  'json',
  'text',
  'base64',
  'dataurl',
  'binary',
  'empty',
  'css',
  'asset',
  'copy',
]);
const VALID_PRESERVE_ENTRY_SIGNATURES = new Set([
  'strict',
  'allow-extension',
  'exports-only',
  false,
]);
const VALID_PLUGIN_HOOK_KEYS = new Set([
  'name',
  'version',
  'options',
  'outputOptions',
  'buildStart',
  'resolveId',
  'resolveDynamicImport',
  'load',
  'transform',
  'moduleParsed',
  'buildEnd',
  'renderStart',
  'banner',
  'footer',
  'intro',
  'outro',
  'renderChunk',
  'augmentChunkHash',
  'renderError',
  'generateBundle',
  'writeBundle',
  'closeBundle',
  'watchChange',
  'closeWatcher',
]);

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (typeof value !== 'object' || value === null) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === 'string');
}

function isStringOrRegExp(value: unknown): boolean {
  return typeof value === 'string' || value instanceof RegExp;
}

function isStringRecord(value: unknown): boolean {
  if (!isPlainObject(value) || Object.getOwnPropertySymbols(value).length > 0) return false;
  for (const v of Object.values(value)) {
    if (typeof v !== 'string') return false;
  }
  return true;
}

function isSimpleValidPlugin(plugin: unknown): boolean {
  if (plugin === null || plugin === undefined || typeof plugin === 'boolean') return true;
  if (Array.isArray(plugin)) return plugin.every(isSimpleValidPlugin);
  if (!isPlainObject(plugin) || Object.getOwnPropertySymbols(plugin).length > 0) return false;
  if (typeof plugin.name !== 'string') return false;
  for (const [hk, hv] of Object.entries(plugin)) {
    if (hv === undefined || hk === 'name') continue;
    if (!VALID_PLUGIN_HOOK_KEYS.has(hk)) return false;
    if (hk === 'version') {
      if (typeof hv !== 'string') return false;
      continue;
    }
    if (typeof hv === 'function') continue;
    if (isPlainObject(hv) && typeof hv.handler === 'function') {
      const hookKeys = Object.keys(hv);
      if (
        hookKeys.every(
          (k) =>
            k === 'handler' ||
            (k === 'order' && (hv.order === 'pre' || hv.order === 'post' || hv.order == null)) ||
            (k === 'sequential' && typeof hv.sequential === 'boolean') ||
            (k === 'filter' && isPlainObject(hv.filter)),
        )
      ) {
        continue;
      }
    }
    return false;
  }
  return true;
}

function isFastValidInputOptions(options: unknown): boolean {
  if (!isPlainObject(options) || Object.getOwnPropertySymbols(options).length > 0) {
    return false;
  }
  for (const [k, v] of Object.entries(options)) {
    if (v === undefined) continue;
    switch (k) {
      case 'input':
        if (typeof v !== 'string' && !isStringArray(v) && !isStringRecord(v)) return false;
        break;
      case 'cwd':
        if (typeof v !== 'string') return false;
        break;
      case 'platform':
        if (typeof v !== 'string' || !VALID_PLATFORMS.has(v)) return false;
        break;
      case 'logLevel':
        if (typeof v !== 'string' || !VALID_LOG_LEVELS.has(v)) return false;
        break;
      case 'tsconfig':
        if (typeof v !== 'string' && typeof v !== 'boolean') return false;
        break;
      case 'shimMissingExports':
        if (typeof v !== 'boolean') return false;
        break;
      case 'preserveEntrySignatures':
        if (!VALID_PRESERVE_ENTRY_SIGNATURES.has(v as any)) return false;
        break;
      case 'external':
        if (
          !isStringOrRegExp(v) &&
          !(Array.isArray(v) && v.every(isStringOrRegExp)) &&
          typeof v !== 'function'
        ) {
          return false;
        }
        break;
      case 'moduleTypes':
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const mt of Object.values(v)) {
          if (typeof mt !== 'string' || !VALID_MODULE_TYPES.has(mt)) return false;
        }
        break;
      case 'checks': {
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [ck, cv] of Object.entries(v)) {
          if (cv === undefined) continue;
          if (
            typeof cv !== 'boolean' ||
            (ck !== 'moduleLevelDirective' &&
              ck !== 'circularDependency' &&
              ck !== 'eval' &&
              ck !== 'unresolvedImport' &&
              ck !== 'pluginTimings' &&
              ck !== 'bundlerTimings' &&
              ck !== 'invalidAnnotation' &&
              ck !== 'largeBarrelModules' &&
              ck !== 'ineffectiveDynamicImport')
          ) {
            return false;
          }
        }
        break;
      }
      case 'transform':
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [tk, tv] of Object.entries(v)) {
          if (tv === undefined) continue;
          if (tk === 'define' && isStringRecord(tv)) continue;
          if (tk === 'target' && (typeof tv === 'string' || isStringArray(tv))) continue;
          return false;
        }
        break;
      case 'treeshake':
        if (typeof v === 'boolean') break;
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [tk, tv] of Object.entries(v)) {
          if (tv === undefined) continue;
          if (
            (tk === 'moduleSideEffects' ||
              tk === 'annotations' ||
              tk === 'unknownGlobalSideEffects' ||
              tk === 'commonjs' ||
              tk === 'propertyReadSideEffects') &&
            typeof tv === 'boolean'
          ) {
            continue;
          }
          if (tk === 'propertyReadSideEffects' && tv === 'always') continue;
          return false;
        }
        break;
      case 'plugins':
        if (!Array.isArray(v) || !v.every(isSimpleValidPlugin)) return false;
        break;
      case 'define':
        if (!isStringRecord(v)) return false;
        break;
      case 'resolve':
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [rk, rv] of Object.entries(v)) {
          if (rv === undefined) continue;
          if (
            (rk === 'extensions' || rk === 'conditionNames' || rk === 'mainFields') &&
            isStringArray(rv)
          ) {
            continue;
          }
          if (rk === 'symlinks' && typeof rv === 'boolean') continue;
          return false;
        }
        break;
      case 'experimental':
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [ek, ev] of Object.entries(v)) {
          if (ev === undefined) continue;
          if (
            (ek === 'lazyBarrel' || ek === 'nativeMagicString' || ek === 'importAttributes') &&
            typeof ev === 'boolean'
          ) {
            continue;
          }
          return false;
        }
        break;
      case 'output':
        break;
      default:
        return false;
    }
  }
  return true;
}

function isFastValidOutputOptions(options: unknown): boolean {
  if (!isPlainObject(options) || Object.getOwnPropertySymbols(options).length > 0) {
    return false;
  }
  for (const [k, v] of Object.entries(options)) {
    if (v === undefined) continue;
    switch (k) {
      case 'dir':
      case 'file':
      case 'entryFileNames':
      case 'chunkFileNames':
      case 'assetFileNames':
      case 'name':
        if (typeof v !== 'string') return false;
        break;
      case 'format':
        if (typeof v !== 'string' || !VALID_FORMATS.has(v)) return false;
        break;
      case 'sourcemap':
        if (typeof v !== 'boolean' && v !== 'inline' && v !== 'hidden') return false;
        break;
      case 'minify':
        if (typeof v !== 'boolean' && v !== 'dce-only') return false;
        break;
      case 'cleanDir':
      case 'codeSplitting':
      case 'inlineDynamicImports':
      case 'sourcemapDebugIds':
      case 'strictExecutionOrder':
      case 'minifyInternalExports':
      case 'preserveModules':
      case 'topLevelVar':
        if (typeof v !== 'boolean') return false;
        break;
      case 'generatedCode':
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [gk, gv] of Object.entries(v)) {
          if (gv === undefined) continue;
          if (gk === 'preset' && (gv === 'es5' || gv === 'es2015')) continue;
          if ((gk === 'symbols' || gk === 'profilerNames') && typeof gv === 'boolean') continue;
          return false;
        }
        break;
      case 'comments':
        if (v === 'none' || v === 'preserve-legal' || typeof v === 'boolean') break;
        if (!isPlainObject(v) || Object.getOwnPropertySymbols(v).length > 0) return false;
        for (const [ck, cv] of Object.entries(v)) {
          if (cv === undefined) continue;
          if (
            (ck === 'legal' || ck === 'annotation' || ck === 'jsdoc') &&
            typeof cv === 'boolean'
          ) {
            continue;
          }
          return false;
        }
        break;
      case 'esModule':
        if (typeof v !== 'boolean' && v !== 'if-default-prop') return false;
        break;
      case 'exports':
        if (typeof v !== 'string' || !VALID_EXPORTS.has(v)) return false;
        break;
      case 'hashCharacters':
        if (typeof v !== 'string' || !VALID_HASH_CHARACTERS.has(v)) return false;
        break;
      case 'plugins':
        if (!Array.isArray(v) || !v.every(isSimpleValidPlugin)) return false;
        break;
      default:
        return false;
    }
  }
  return true;
}

export function validateOptionFast<T>(key: 'input' | 'output', options: T): void {
  if (typeof options !== 'object') {
    throw new Error(
      `Invalid ${key} options. Expected an Object but received ${JSON.stringify(options)}.`,
    );
  }
  if (globalThis.process?.env?.ROLLUP_TEST) return;
  if (key === 'input' ? isFastValidInputOptions(options) : isFastValidOutputOptions(options)) {
    return;
  }
  validateOption(key, options);
}

export function isFastValidCliOptions(options: Record<string, unknown>): boolean {
  if (!isPlainObject(options) || Object.getOwnPropertySymbols(options).length > 0) {
    return false;
  }
  for (const [k, v] of Object.entries(options)) {
    if (v === undefined) continue;
    switch (k) {
      case 'config':
        if (typeof v !== 'string' && typeof v !== 'boolean') return false;
        break;
      case 'help':
      case 'version':
      case 'watch':
      case 'minify':
      case 'cleanDir':
        if (typeof v !== 'boolean') return false;
        break;
      case 'dir':
      case 'file':
      case 'cwd':
      case 'entryFileNames':
      case 'chunkFileNames':
      case 'assetFileNames':
        if (typeof v !== 'string') return false;
        break;
      case 'format':
        if (typeof v !== 'string' || !VALID_FORMATS.has(v)) return false;
        break;
      case 'sourcemap':
        if (typeof v !== 'boolean' && v !== 'inline' && v !== 'hidden') return false;
        break;
      case 'platform':
        if (typeof v !== 'string' || !VALID_PLATFORMS.has(v)) return false;
        break;
      case 'logLevel':
        if (typeof v !== 'string' || !VALID_LOG_LEVELS.has(v)) return false;
        break;
      case 'configLoader':
        if (v !== 'auto' && v !== 'native' && v !== 'register') return false;
        break;
      default:
        return false;
    }
  }
  return true;
}
