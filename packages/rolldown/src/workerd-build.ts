// The workerd bundle aliases `src/binding.cjs` to `src/workerd-binding-proxy.ts` (see
// `aliasWorkerdPipelineModules` in `build.ts`), so every binding call of the pipeline goes to the
// instance that `runOperation` entered.
import { build as rolldownBuild } from './api/build';
import type { InputOptions } from './options/input-options';
import type { OutputOptions } from './options/output-options';
import { getLazyFields } from './types/plain-object-like';
import type { OutputAsset, OutputChunk, RolldownOutput } from './types/rolldown-output';
import { minifySync, type MinifyOptions, type MinifyResult } from './utils/minify';
import { transformSync, type TransformOptions, type TransformResult } from './utils/transform';
import { runOperation, type WorkerdRolldownInstance } from './workerd-managed-instance';

/** Where a workerd call runs. */
export interface WorkerdInstanceTarget {
  /**
   * A live instance created by `createInstance()`. The caller keeps ownership
   * and disposes it.
   */
  instance: WorkerdRolldownInstance;
}

export interface WorkerdBuildOptions extends InputOptions, WorkerdInstanceTarget {
  /** Output options for the in-memory `generate()` pass. */
  output?: OutputOptions;
  /**
   * The tsconfig file to use. There is no file system to find one in, so the
   * default is `false`; a path works when a plugin loads that file.
   * @default false
   */
  tsconfig?: boolean | string;
}

export interface WorkerdTransformOptions extends TransformOptions, WorkerdInstanceTarget {}

export interface WorkerdMinifyOptions extends MinifyOptions, WorkerdInstanceTarget {}

/**
 * Bundle once, in memory, with the rollup-style options (`input`, `plugins`,
 * `output`, ...). Builds on the same instance may overlap; a build on another
 * instance rejects while one is active, so share one module-scope instance.
 */
export async function build(options: WorkerdBuildOptions): Promise<RolldownOutput> {
  const {
    instance,
    output = {},
    tsconfig = false,
    ...inputOptions
  }: Partial<WorkerdBuildOptions> = options ?? {};
  return runOperation(instance, async () => {
    try {
      return toPlainOutput(
        await rolldownBuild({ ...inputOptions, tsconfig, output, write: false }),
      );
    } finally {
      await afterPendingFinalizers();
    }
  });
}

/**
 * Reads every lazy output field into plain data while the instance is entered, so the result never
 * calls into an instance that is disposed by the time it is read.
 */
function toPlainOutput(output: RolldownOutput): RolldownOutput {
  const plain = { output: output.output.map(toPlainOutputItem) } as RolldownOutput;
  if (output.mangleCache !== undefined) plain.mangleCache = output.mangleCache;
  return plain;
}

function toPlainOutputItem(item: OutputChunk | OutputAsset): OutputChunk | OutputAsset {
  const plain: Record<string, unknown> = { type: item.type };
  for (const field of getLazyFields(item)) {
    plain[field] = item[field as keyof typeof item];
  }
  if (item.type === 'chunk') {
    plain.modules = Object.fromEntries(
      Object.entries(item.modules).map(([id, module]) => [id, { ...module }]),
    );
  }
  return plain as unknown as OutputChunk | OutputAsset;
}

// emnapi releases the references of the plugin hooks, and through them the build's plugin context
// data, in a later task. workerd drops the pending tasks of a request when it returns, so the build
// waits for that task.
function afterPendingFinalizers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

/**
 * Transform one file (TypeScript, JSX, syntax lowering, `define`, ...), like esbuild's
 * `transform`. Nothing is read from disk: pass `tsconfig` as inline options when needed.
 */
export async function transform(
  filename: string,
  sourceText: string,
  options: WorkerdTransformOptions,
): Promise<TransformResult> {
  const { instance, ...transformOptions }: Partial<WorkerdTransformOptions> = options ?? {};
  return runOperation(instance, () => transformSync(filename, sourceText, transformOptions));
}

/** Minify one file. */
export async function minify(
  filename: string,
  sourceText: string,
  options: WorkerdMinifyOptions,
): Promise<MinifyResult> {
  const { instance, ...minifyOptions }: Partial<WorkerdMinifyOptions> = options ?? {};
  return runOperation(instance, () => minifySync(filename, sourceText, minifyOptions));
}
