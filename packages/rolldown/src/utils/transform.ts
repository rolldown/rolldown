import {
  enhancedTransform as originalTransform,
  enhancedTransformSync as originalTransformSync,
  type BindingEnhancedTransformOptions,
  type BindingEnhancedTransformResult,
} from '../binding.cjs';
import type { TsconfigCache } from './resolve-tsconfig';
import type { RolldownLog } from '../get-log-filter';
import { normalizeBindingError } from './error';

// process is undefined for browser build
const yarnPnp = typeof process === 'object' && !!process.versions?.pnp;

/**
 * Options for transforming a code.
 *
 * @category Utilities
 */
export interface TransformOptions extends BindingEnhancedTransformOptions {}

/**
 * Result of transforming a code.
 *
 * @category Utilities
 */
export type TransformResult = Omit<BindingEnhancedTransformResult, 'errors' | 'warnings'> & {
  errors: Error[];
  warnings: RolldownLog[];
};

export type {
  BindingTsconfigRawOptions as TsconfigRawOptions,
  BindingTsconfigCompilerOptions as TsconfigCompilerOptions,
} from '../binding.cjs';

function normalizeBindingWarning(warning: BindingEnhancedTransformResult['warnings'][number]) {
  if (warning.type === 'JsError') {
    return warning.field0 as RolldownLog;
  }
  return {
    code: warning.field0.kind,
    message: warning.field0.message,
    id: warning.field0.id,
    exporter: warning.field0.exporter,
    loc: warning.field0.loc,
    pos: warning.field0.pos,
  } satisfies RolldownLog;
}

// Default `cwd` to `process.cwd()` as the bundler does. Node caches it, so it keeps working after
// the working directory is deleted, where the binding's own `getcwd` lookup would fail.
function withDefaultCwd(options: TransformOptions | null | undefined) {
  if (options?.cwd != null || typeof process !== 'object' || typeof process.cwd !== 'function') {
    return options;
  }
  return { ...options, cwd: process.cwd() };
}

/**
 * Transpile a JavaScript or TypeScript into a target ECMAScript version, asynchronously.
 *
 * Note: This function can be slower than `transformSync` due to the overhead of spawning a thread.
 *
 * @param filename The name of the file being transformed. If this is a
 * relative path, consider setting the {@linkcode TransformOptions#cwd} option.
 * @param sourceText The source code to transform.
 * @param options The transform options including tsconfig and inputMap. See {@linkcode TransformOptions} for more information.
 * @param cache Optional tsconfig cache for reusing resolved tsconfig across multiple transforms.
 * Used when `options.tsconfig` is `true` or a path. For a path, construct the
 * cache with the same path.
 *
 * @returns a promise that resolves to an object containing the transformed code,
 * source maps, and any errors that occurred during parsing or transformation.
 *
 * @category Utilities
 * @experimental
 * @since 1.0.0-rc.4
 */
export async function transform(
  filename: string,
  sourceText: string,
  options?: TransformOptions | null,
  cache?: TsconfigCache | null,
): Promise<TransformResult> {
  const result = await originalTransform(
    filename,
    sourceText,
    withDefaultCwd(options),
    cache?.resolver,
    yarnPnp,
  );
  return {
    ...result,
    errors: result.errors.map(normalizeBindingError),
    warnings: result.warnings.map(normalizeBindingWarning),
  };
}

/**
 * Transpile a JavaScript or TypeScript into a target ECMAScript version.
 *
 * @param filename The name of the file being transformed. If this is a
 * relative path, consider setting the {@linkcode TransformOptions#cwd} option.
 * @param sourceText The source code to transform.
 * @param options The transform options including tsconfig and inputMap. See {@linkcode TransformOptions} for more information.
 * @param cache Optional tsconfig cache for reusing resolved tsconfig across multiple transforms.
 * Used when `options.tsconfig` is `true` or a path. For a path, construct the
 * cache with the same path.
 *
 * @returns an object containing the transformed code, source maps, and any errors
 * that occurred during parsing or transformation.
 *
 * @category Utilities
 * @experimental
 * @since 1.0.0-rc.4
 */
export function transformSync(
  filename: string,
  sourceText: string,
  options?: TransformOptions | null,
  cache?: TsconfigCache | null,
): TransformResult {
  const result = originalTransformSync(
    filename,
    sourceText,
    withDefaultCwd(options),
    cache?.resolver,
    yarnPnp,
  );
  return {
    ...result,
    errors: result.errors.map(normalizeBindingError),
    warnings: result.warnings.map(normalizeBindingWarning),
  };
}
