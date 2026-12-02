/**
 * Runs a run of consecutive JS `resolveId` / `load` hooks with one crossing from Rust.
 *
 * Prototype for the `perf/batch-js-hooks-study` investigation. Rust hands over the members of
 * the run (their `batchId`s and one context each, already filtered by their hook filters) and
 * the hook arguments once. Each member is called through the same bindingified function a
 * single call would use, so timings, error annotation and result conversion are unchanged.
 * The run stops at the first non-null result or the first error, and reports which member it
 * was so Rust can attribute it.
 */
import type {
  BindingHookLoadExtraArgs,
  BindingHookResolveIdExtraArgs,
  BindingInputOptions,
  BindingLoadPluginContext,
  BindingPluginContext,
  BindingPluginOptions,
} from '../binding.cjs';
import { isPromiseLike } from '../utils/misc';

type BatchResult<T> = { index: number; output?: T; error?: unknown } | undefined;

function runFrom<T>(
  count: number,
  start: number,
  call: (i: number) => T | undefined | PromiseLike<T | undefined>,
): BatchResult<T> | Promise<BatchResult<T>> {
  for (let i = start; i < count; i++) {
    let ret;
    try {
      ret = call(i);
    } catch (error) {
      return { index: i, error };
    }
    if (isPromiseLike(ret)) {
      return Promise.resolve(ret).then(
        (output) => (output != null ? { index: i, output } : runFrom(count, i + 1, call)),
        (error) => ({ index: i, error }),
      );
    }
    if (ret != null) {
      return { index: i, output: ret };
    }
  }
  return undefined;
}

export function createBatchHooks(
  registry: BindingPluginOptions[],
): Pick<BindingInputOptions, 'batchResolveId' | 'batchLoad'> {
  return {
    batchResolveId: (
      ids: number[],
      ctxs: BindingPluginContext[],
      specifier: string,
      importer: string | null | undefined,
      options: BindingHookResolveIdExtraArgs,
    ) => {
      // Each plugin gets its own options object, as it does when Rust calls it alone: the
      // bindingified hook completes it in place, and the plugin may mutate it.
      const base = { ...options };
      return runFrom(ids.length, 0, (i) =>
        registry[ids[i]].resolveId!(ctxs[i], specifier, importer, i === 0 ? options : { ...base }),
      ) as any;
    },
    batchLoad: (
      ids: number[],
      ctxs: BindingLoadPluginContext[],
      id: string,
      options: BindingHookLoadExtraArgs | null | undefined,
    ) => {
      return runFrom(ids.length, 0, (i) =>
        registry[ids[i]].load!(
          ctxs[i],
          id,
          options == null || i === 0
            ? options
            : { ...options, attributes: { ...options.attributes } },
        ),
      ) as any;
    },
  };
}
