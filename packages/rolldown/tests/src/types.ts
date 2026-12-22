import type { OutputOptions, RolldownOptions, RolldownOutput } from 'rolldown';
import type { TestContext } from 'vitest';

export type WithoutValue = 0;
type OutputOptsToOutputInner<OutputOpts extends undefined | OutputOptions | OutputOptions[]> =
  OutputOpts extends OutputOptions[]
    ? OutputOpts extends undefined | OutputOptions
      ? RolldownOutput[] | RolldownOutput
      : RolldownOutput[]
    : RolldownOutput;
type OutputOptsToOutput<
  OutputOpts extends WithoutValue | undefined | OutputOptions | OutputOptions[],
> = [WithoutValue] extends [OutputOpts]
  ? RolldownOutput
  : OutputOptsToOutputInner<Exclude<OutputOpts, WithoutValue>>;

export interface TestConfig<
  OutputOpts extends WithoutValue | undefined | OutputOptions | OutputOptions[] =
    | undefined
    | OutputOptions
    | OutputOptions[],
> {
  skip?: boolean;
  retry?: number;
  config?: RolldownOptions & { output?: OutputOpts };
  beforeTest?: () => Promise<void> | void;
  /**
   * Fixtures run concurrently, so snapshot matchers must use `expect` from `context`.
   * The global `expect` can lose track of the current test.
   */
  afterTest?: (
    output: OutputOptsToOutput<OutputOpts>,
    context: TestContext,
  ) => Promise<void> | void;
  /** See `afterTest` for `context`. */
  catchError?: (err: unknown, context: TestContext) => Promise<void> | void;
}

export type { Plugin } from 'rolldown';
