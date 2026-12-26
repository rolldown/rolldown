import { BindingBundler, shutdownAsyncRuntime, startAsyncRuntime } from '../binding.cjs';
import type { InputOptions } from '../options/input-options';
import { logOptionWarnings, PluginDriver } from '../plugin/plugin-driver';
import { createBundlerOptions } from '../utils/create-bundler-option';
import { unwrapBindingResult } from '../utils/error';
import { noop } from '../utils/misc';
import { validateOption } from '../utils/validator';

/**
 * This is an experimental API. Its behavior may change in the future.
 *
 * - Calling this API will only execute the `scan/build` stage of rolldown.
 * - `scan` will clean up all resources automatically, but if you want to ensure timely cleanup, you need to wait for the returned promise to resolve.
 *
 * @example To ensure cleanup of resources, use the returned promise to wait for the scan to complete.
 * ```ts
 * import { scan } from 'rolldown/api/experimental';
 *
 * const cleanupPromise = await scan(...);
 * await cleanupPromise;
 * // Now all resources have been cleaned up.
 * ```
 */
export const scan = async (
  rawInputOptions: InputOptions,
  rawOutputOptions = {},
): Promise<Promise<void>> => {
  const optionWarnings = [
    ...validateOption('input', rawInputOptions),
    ...validateOption('output', rawOutputOptions),
  ];

  const inputOptions = await PluginDriver.callOptionsHook(rawInputOptions);
  await logOptionWarnings(inputOptions, optionWarnings);

  const bundlerOptions = await createBundlerOptions(inputOptions, rawOutputOptions, false);

  const bundler = new BindingBundler();

  startAsyncRuntime();

  // On the error path `cleanup` runs from both `catch` and `finally`, so it must be idempotent.
  let cleanedUp = false;
  async function cleanup() {
    if (cleanedUp) return;
    cleanedUp = true;
    try {
      await bundler.close();
    } finally {
      shutdownAsyncRuntime();
    }
  }

  let cleanupPromise = Promise.resolve();

  try {
    const result = await bundler.scan(bundlerOptions);
    unwrapBindingResult(result);
  } catch (err) {
    await cleanup().catch(noop);
    throw err;
  } finally {
    cleanupPromise = cleanup();
  }

  // Instead of blocking here, we return a promise to let the caller decide when to wait for cleanup.
  return cleanupPromise;
};
