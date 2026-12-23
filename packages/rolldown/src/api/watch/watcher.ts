import {
  type BindingBundlerOptions,
  type BindingWatcherBundler,
  type BindingWatcherEvent,
  BindingWatcher,
  shutdownAsyncRuntime,
  startAsyncRuntime,
} from '../../binding.cjs';
import { aggregateBindingErrorsIntoJsError } from '../../utils/error';
import type { InputOptions } from '../../options/input-options';
import type { OutputOptions } from '../../options/output-options';
import type { WatchOptions } from '../../options/watch-options';
import type { RolldownOutput } from '../../types/rolldown-output';
import { PluginDriver } from '../../plugin/plugin-driver';
import { createBundlerOptions } from '../../utils/create-bundler-option';
import { arraify } from '../../utils/misc';
import { RolldownBuild } from '../rolldown/rolldown-build';
import type { RolldownWatcherEvent, WatcherEmitter } from './watch-emitter';

type WatchResultHandle = Pick<BindingWatcherBundler, 'close'>;

/** The bundle object passed as the `result` of a watch `BUNDLE_END` or `ERROR` event. */
class WatchBuildResult {
  #inner: WatchResultHandle;
  #inputOptions: InputOptions | undefined;

  constructor(inner: WatchResultHandle, inputOptions: InputOptions | undefined) {
    this.#inner = inner;
    this.#inputOptions = inputOptions;
  }

  close(): Promise<void> {
    return this.#inner.close();
  }

  generate(outputOptions: OutputOptions = {}): Promise<RolldownOutput> {
    return this.#build(false, outputOptions);
  }

  write(outputOptions: OutputOptions = {}): Promise<RolldownOutput> {
    return this.#build(true, outputOptions);
  }

  async #build(isWrite: boolean, outputOptions: OutputOptions): Promise<RolldownOutput> {
    if (!this.#inputOptions) {
      throw new Error('Cannot generate outputs for a watcher event that did not start a build.');
    }
    // Like Rollup, `result.generate`/`result.write` create a new output from the input options.
    // Rolldown's bundle is single-use, so a fresh `RolldownBuild` produces the additional output.
    const build = new RolldownBuild(this.#inputOptions);
    try {
      return isWrite ? await build.write(outputOptions) : await build.generate(outputOptions);
    } finally {
      await build.close();
    }
  }
}

function toBuildInputOptions(options: InputOptions): InputOptions {
  const { watch: _watch, ...rest } = options as InputOptions & { watch?: unknown };
  const { output: _output, ...inputOptions } = rest as InputOptions & { output?: unknown };
  return inputOptions;
}

function toError(err: unknown): Error {
  try {
    if (err instanceof Error) return err;
    return new Error(String(err));
  } catch {
    try {
      return new Error(Object.prototype.toString.call(err));
    } catch {
      return new Error(`[unprintable ${typeof err}]`);
    }
  }
}

async function emitWatcherEvent(
  emitter: WatcherEmitter,
  event: RolldownWatcherEvent,
): Promise<void> {
  try {
    await emitter.emit('event', event);
  } catch (err) {
    console.error('watcher on_event listener error:', err);
  }
}

async function emitSetupErrorEvents(
  emitter: WatcherEmitter,
  errors: readonly Error[],
  isClosed: () => boolean,
): Promise<void> {
  for (const error of errors) {
    if (isClosed()) return;
    await emitWatcherEvent(emitter, {
      code: 'ERROR',
      error,
      result: new WatchBuildResult({ close: async () => {} }, undefined),
    });
  }
}

async function emitSetupErrors(
  emitter: WatcherEmitter,
  errors: readonly Error[],
  isClosed: () => boolean,
): Promise<void> {
  if (isClosed()) return;
  await emitWatcherEvent(emitter, { code: 'START' });
  await emitSetupErrorEvents(emitter, errors, isClosed);
  if (isClosed()) return;
  await emitWatcherEvent(emitter, { code: 'END' });
}

function createEventCallback(
  emitter: WatcherEmitter,
  taskInputOptions: readonly InputOptions[],
  initialFailedSlots?: readonly Error[][],
  isClosed: () => boolean = () => false,
): (event: BindingWatcherEvent) => Promise<void> {
  // Interleave tasks that failed option setup into the initial build cycle at their original
  // config/output positions so valid sibling watch tasks still run and write their outputs.
  let nextFailedSlot = initialFailedSlots ? 0 : -1;

  const flushFailedSlot = async (slot: number) => {
    if (!initialFailedSlots || slot < 0 || slot >= initialFailedSlots.length) return;
    await emitSetupErrorEvents(emitter, initialFailedSlots[slot], isClosed);
  };

  return async (event: BindingWatcherEvent) => {
    const resultForTask = (handle: WatchResultHandle) => {
      const taskIndex = event.taskIndex();
      const inputOptions = typeof taskIndex === 'number' ? taskInputOptions[taskIndex] : undefined;
      return new WatchBuildResult(handle, inputOptions);
    };
    switch (event.eventKind()) {
      case 'event': {
        const code = event.bundleEventKind();
        if (code === 'BUNDLE_END') {
          const { duration, output, result } = event.bundleEndData();
          const bundleEndEvent: RolldownWatcherEvent = {
            code: 'BUNDLE_END',
            duration,
            output: [output],
            result: resultForTask(result),
          };
          if (nextFailedSlot >= 0) {
            await emitWatcherEvent(emitter, bundleEndEvent);
            await flushFailedSlot(nextFailedSlot++);
          } else {
            await emitter.emit('event', bundleEndEvent);
          }
        } else if (code === 'ERROR') {
          const data = event.bundleErrorData();
          const errorEvent: RolldownWatcherEvent = {
            code: 'ERROR',
            error: aggregateBindingErrorsIntoJsError(data.error),
            result: resultForTask(data.result),
          };
          if (nextFailedSlot >= 0) {
            await emitWatcherEvent(emitter, errorEvent);
            await flushFailedSlot(nextFailedSlot++);
          } else {
            await emitter.emit('event', errorEvent);
          }
        } else if (code === 'START') {
          if (nextFailedSlot === 0) {
            await emitWatcherEvent(emitter, { code: 'START' });
            await flushFailedSlot(nextFailedSlot++);
          } else {
            await emitter.emit('event', { code: 'START' });
          }
        } else if (code === 'END') {
          if (initialFailedSlots && nextFailedSlot >= 0) {
            while (nextFailedSlot < initialFailedSlots.length) {
              await flushFailedSlot(nextFailedSlot++);
            }
            nextFailedSlot = -1;
            if (isClosed()) return;
          }
          await emitter.emit('event', { code: 'END' });
        } else {
          await emitter.emit('event', { code: code as 'BUNDLE_START' });
        }
        break;
      }
      case 'change': {
        const { path, kind } = event.watchChangeData();
        await emitter.emit('change', path, {
          event: kind as 'create' | 'update' | 'delete',
        });
        break;
      }
      case 'restart':
        await emitter.emit('restart');
        break;
      case 'close':
        await emitter.emit('close');
        break;
    }
  };
}

class Watcher {
  closed: boolean;
  inner: BindingWatcher;
  emitter: WatcherEmitter;

  constructor(emitter: WatcherEmitter, inner: BindingWatcher) {
    this.closed = false;
    this.inner = inner;
    this.emitter = emitter;
    startAsyncRuntime();
    emitter.close = () => this.close();

    // Defer so watch() returns the emitter before the first build,
    // giving the caller a chance to attach .on() handlers.
    // This matches Rollup's constructor: process.nextTick(() => this.run())
    process.nextTick(() => this.run());
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    try {
      await this.inner.close();
    } finally {
      shutdownAsyncRuntime();
    }
  }

  private async run(): Promise<void> {
    await this.inner.run();
    // No `.await`: Create pending Promise to keep Node.js event loop alive
    this.inner.waitForClose();
  }
}

export async function createWatcher(
  emitter: WatcherEmitter,
  input: WatchOptions | WatchOptions[],
): Promise<void> {
  // A `close()` before the watcher exists stops its creation, so emit `close` here.
  let closed = false;
  emitter.close = async () => {
    if (closed) return;
    closed = true;
    await emitter.emit('close');
  };

  const failedSlots: Error[][] = [[]];
  try {
    const options = arraify(input);
    const settled = await Promise.allSettled(
      options
        .map((option) =>
          arraify(option.output || {}).map(async (output) => {
            const inputOptions = await PluginDriver.callOptionsHook(option, true);
            return {
              inputOptions: toBuildInputOptions(inputOptions),
              bindingOptions: await createBundlerOptions(inputOptions, output, true),
            };
          }),
        )
        .flat(),
    );
    if (closed) return;

    const validOptions: BindingBundlerOptions[] = [];
    const taskInputOptions: InputOptions[] = [];
    let hasFailedTasks = false;
    for (const result of settled) {
      if (result.status === 'fulfilled') {
        validOptions.push(result.value.bindingOptions);
        taskInputOptions.push(result.value.inputOptions);
        failedSlots.push([]);
      } else {
        hasFailedTasks = true;
        failedSlots[failedSlots.length - 1].push(toError(result.reason));
      }
    }

    if (validOptions.length === 0 && hasFailedTasks) {
      const errors = failedSlots[0];
      // Defer so watch() returns the emitter before START/ERROR/END fire, matching
      // Watcher's nextTick startup. See internal-docs/watch-mode/implementation.md.
      process.nextTick(() => {
        void emitSetupErrors(emitter, errors, () => closed);
      });
      return;
    }

    let watcher: Watcher | undefined;
    const callback = createEventCallback(
      emitter,
      taskInputOptions,
      hasFailedTasks ? failedSlots : undefined,
      () => watcher?.closed ?? closed,
    );
    const bindingWatcher = new BindingWatcher(validOptions, callback);
    watcher = new Watcher(emitter, bindingWatcher);
  } catch (err) {
    if (closed) return;
    const errors = [...failedSlots.flat(), toError(err)];
    // Defer so watch() returns the emitter before START/ERROR/END fire, matching
    // Watcher's nextTick startup. See internal-docs/watch-mode/implementation.md.
    process.nextTick(() => {
      void emitSetupErrors(emitter, errors, () => closed);
    });
  }
}
