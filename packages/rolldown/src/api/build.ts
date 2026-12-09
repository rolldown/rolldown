import { __napiBindingTarget } from '../binding.cjs';
import type { InputOptions } from '../options/input-options';
import type { OutputOptions } from '../options/output-options';
import type { RolldownOutput } from '../types/rolldown-output';
import { RolldownOutputImpl } from '../types/rolldown-output-impl';
import { rolldown } from './rolldown';

/**
 * The options for {@linkcode build} function.
 *
 * @experimental
 * @category Programmatic APIs
 */
export type BuildOptions = InputOptions & {
  /**
   * Write the output to the file system
   *
   * @default true
   */
  write?: boolean;
  output?: OutputOptions;
};

/**
 * Build a single output.
 *
 * @param options The build options.
 * @returns A Promise that resolves to the build output.
 */
async function build(options: BuildOptions): Promise<RolldownOutput>;
/**
 * Build multiple outputs __in parallel__.
 *
 * @param options The build options.
 * @returns A Promise that resolves to the build outputs for each option.
 */
async function build(options: BuildOptions[]): Promise<RolldownOutput[]>;
/**
 * The API similar to esbuild's `build` function.
 *
 * @example
 * ```js
 * import { build } from 'rolldown';
 *
 * const result = await build({
 *   input: 'src/main.js',
 *   output: {
 *     file: 'bundle.js',
 *   },
 * });
 * console.log(result);
 * ```
 *
 * @experimental
 * @category Programmatic APIs
 */
async function build(
  options: BuildOptions | BuildOptions[],
): Promise<RolldownOutput | RolldownOutput[]> {
  if (Array.isArray(options)) {
    return Promise.all(options.map((opts) => build(opts)));
  } else {
    const { output, write = true, ...inputOptions } = options;
    if (inputOptions.watch) {
      console.warn(
        '`watch` option is ignored because `build()` does not support watch mode. Please use the `watch()` API instead.',
      );
    }
    const build = await rolldown(inputOptions);
    try {
      const result = write ? await build.write(output) : await build.generate(output);
      return isWasm && result instanceof RolldownOutputImpl
        ? RolldownOutputImpl.take(result)
        : result;
    } finally {
      await build.close();
      if (isWasm) await afterPendingFinalizers();
    }
  }
}

// The GC does not see Wasm memory, so on wasm `build()` moves the outputs to plain data: their
// Wasm memory is free when it returns, not when the GC collects the binding objects.
const isWasm = __napiBindingTarget !== 'native';

// emnapi releases the references of the plugin hooks, and through them the build's plugin context
// data, in a `setImmediate` task. workerd drops such a task when the request returns.
function afterPendingFinalizers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

export { build };
