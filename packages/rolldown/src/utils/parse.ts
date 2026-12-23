import {
  parse as originalParse,
  type ParseResult as BindingParseResult,
  type ParserOptions as BindingParserOptions,
  parseSync as originalParseSync,
} from '../binding.cjs';
// @ts-ignore
import * as oxcParserWrap from 'oxc-parser/src-js/wrap.js';
import {
  canAutoUseRawTransfer,
  isRawTransferSupported,
  parseAsyncRaw,
  parseSyncRaw,
} from './raw-transfer';

const RAW_TRANSFER_UNSUPPORTED_ERROR =
  '`rawTransfer` option is not supported on 32-bit or big-endian systems, ' +
  'or runtimes that do not support external `ArrayBuffer`s (e.g. Electron, WASI/browser)';

/**
 * Result of parsing a code
 *
 * @category Utilities
 */
export interface ParseResult extends BindingParseResult {}

/**
 * Options for parsing a code
 *
 * @category Utilities
 */
export interface ParserOptions extends Omit<BindingParserOptions, 'rawTransfer'> {
  /**
   * Transfer the AST from Rust to JS via raw transfer instead of JSON.
   *
   * When omitted, raw transfer is used on supported platforms unless `range` is set, and JSON
   * is used otherwise. Set to `false` to always use JSON, or `true` to require raw transfer
   * (throws if {@linkcode rawTransferSupported} returns `false`).
   *
   * @since unreleased
   */
  rawTransfer?: boolean;
}

/**
 * Check if raw transfer is supported on this platform.
 *
 * Raw transfer is supported on 64-bit little-endian platforms whose JS runtime supports
 * external `ArrayBuffer`s (excludes 32-bit, big-endian, WASI/browser, and Electron).
 *
 * @category Utilities
 * @since unreleased
 */
export function rawTransferSupported(): boolean {
  if (import.meta.wasmBuild) return false;
  return isRawTransferSupported();
}

function resolveRawTransferMode(
  options?: ParserOptions | null,
): 'json' | 'raw-auto' | 'raw-required' {
  if (options?.rawTransfer === false) return 'json';
  if (options?.rawTransfer === true) {
    if (!isRawTransferSupported()) throw new Error(RAW_TRANSFER_UNSUPPORTED_ERROR);
    return 'raw-required';
  }
  // With `range`, raw transfer also adds `range` to comments, module records and error labels.
  if (options?.range) return 'json';
  return canAutoUseRawTransfer() ? 'raw-auto' : 'json';
}

/**
 * Parse JS/TS source asynchronously on a separate thread.
 *
 * Note that not all of the workload can happen on a separate thread.
 * Parsing on Rust side does happen in a separate thread, but deserialization of the AST to JS objects
 * has to happen on current thread. This synchronous deserialization work typically outweighs
 * the asynchronous parsing by a factor of between 3 and 20.
 *
 * i.e. the majority of the workload cannot be parallelized by using this method.
 *
 * Generally {@linkcode parseSync} is preferable to use as it does not have the overhead of spawning a thread.
 * If you need to parallelize parsing multiple files, it is recommended to use worker threads.
 *
 * @category Utilities
 * @since 1.0.0-rc.4
 */
export async function parse(
  filename: string,
  sourceText: string,
  options?: ParserOptions | null,
): Promise<ParseResult> {
  if (!import.meta.wasmBuild) {
    const mode = resolveRawTransferMode(options);
    if (mode !== 'json') {
      options = options == null ? options : { ...options };
      const result = await parseAsyncRaw(filename, sourceText, options, mode === 'raw-required');
      if (result !== null) return result;
    }
  } else if (options?.rawTransfer === true) {
    throw new Error(RAW_TRANSFER_UNSUPPORTED_ERROR);
  }
  return oxcParserWrap.wrap(await originalParse(filename, sourceText, options));
}

/**
 * Parse JS/TS source synchronously on current thread.
 *
 * This is generally preferable over {@linkcode parse} (async) as it does not have the overhead
 * of spawning a thread, and the majority of the workload cannot be parallelized anyway
 * (see {@linkcode parse} documentation for details).
 *
 * If you need to parallelize parsing multiple files, it is recommended to use worker threads
 * with {@linkcode parseSync} rather than using {@linkcode parse}.
 *
 * @category Utilities
 * @since 1.0.0-rc.4
 */
export function parseSync(
  filename: string,
  sourceText: string,
  options?: ParserOptions | null,
): ParseResult {
  if (!import.meta.wasmBuild) {
    const mode = resolveRawTransferMode(options);
    if (mode !== 'json') {
      const result = parseSyncRaw(filename, sourceText, options, mode === 'raw-required');
      if (result !== null) return result;
    }
  } else if (options?.rawTransfer === true) {
    throw new Error(RAW_TRANSFER_UNSUPPORTED_ERROR);
  }
  return oxcParserWrap.wrap(originalParseSync(filename, sourceText, options));
}
