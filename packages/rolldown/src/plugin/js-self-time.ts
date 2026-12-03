/**
 * Time each JavaScript plugin hook call spends running on the JS thread, for devtools.
 *
 * The bundler core times a hook call from its start event to its end event. For a JS plugin
 * that span also holds the time the call waited for the single JS thread while other calls ran
 * on it, so on a busy build it ranks queueing rather than work. This module measures what the
 * call itself ran: the handler's synchronous part, plus every promise continuation the call
 * scheduled, until its result settled.
 *
 * Continuations are attributed with V8 promise hooks. A promise created while a call runs is
 * tagged with that call; when a reaction of a tagged promise runs, the clock runs for the call.
 * `await` creates its promise in the awaiting code, so the code after an `await` is charged to
 * the call that awaited. Only the moments where the running call changes read the clock.
 *
 * What it misses: GC is charged to whichever call was running; a plain callback (a timer, an
 * `fs` callback) is not a promise reaction, so it counts only from the promise it resolves on;
 * work after the result settled is dropped.
 *
 * Only installed when devtools is enabled; otherwise no hook is wrapped and no promise hook is
 * registered. See internal-docs/devtools/implementation.md, "JS thread self time".
 */

import { promiseHooks } from 'node:v8';
import { isPromiseLike } from '../utils/misc';

/**
 * The hooks whose JS thread time the devtools report aggregates. A call passes the index to
 * Rust, which keeps the same list (`JS_SELF_TIME_HOOKS` in `crates/rolldown_plugin`).
 */
export const JS_SELF_TIME_HOOKS = ['resolveId', 'load', 'transform', 'renderChunk'] as const;
export type JsSelfTimeHook = (typeof JS_SELF_TIME_HOOKS)[number];

/** The binding plugin contexts all have this method. */
interface JsSelfTimeRecorder {
  recordJsSelfTime(hook: number, micros: number): void;
}

/** One hook call. `ms` grows each time the call runs on the JS thread. */
interface CallClock {
  ms: number;
}

const CALL = Symbol('rolldown.jsSelfTimeCall');
const U32_MAX = 0xffff_ffff;

let current: CallClock | undefined;
let since = 0;
/** What ran before each promise reaction in progress, restored when it ends. */
const outer: (CallClock | undefined)[] = [];

/** Charges the time since the last switch to the call that ran, then runs `next`. */
function switchTo(next: CallClock | undefined): void {
  const now = performance.now();
  if (current !== undefined) {
    current.ms += now - since;
  }
  current = next;
  since = now;
}

let stopHook: (() => void) | undefined;
/** Measured calls not settled yet. The promise hook is registered only while there are any. */
let inFlight = 0;
let stopScheduled = false;

function startHook(): void {
  // The browser build has no `node:v8`, and some runtimes lack `promiseHooks`. There, only the
  // synchronous part of each call is measured.
  if (
    import.meta.browserBuild === true ||
    stopHook !== undefined ||
    typeof promiseHooks?.createHook !== 'function'
  ) {
    return;
  }
  stopHook = promiseHooks.createHook({
    init(promise) {
      if (current !== undefined) {
        (promise as any)[CALL] = current;
      }
    },
    before(promise) {
      outer.push(current);
      const call: CallClock | undefined = (promise as any)[CALL];
      if (call !== current) {
        switchTo(call);
      }
    },
    after() {
      const previous = outer.pop();
      if (previous !== current) {
        switchTo(previous);
      }
    },
  }) as () => void;
}

/**
 * Unregisters the promise hook once no measured call has been in flight for a turn of the
 * event loop, so code that runs after the build pays nothing. Deferring the stop keeps a build
 * that goes idle between calls from registering it again for every call.
 */
function scheduleStop(): void {
  if (stopScheduled) {
    return;
  }
  stopScheduled = true;
  setImmediate(() => {
    stopScheduled = false;
    if (inFlight === 0 && stopHook !== undefined) {
      stopHook();
      stopHook = undefined;
      outer.length = 0;
    }
  }).unref();
}

/**
 * Ends the measurement of a call. Runs on the JS thread, which JS-heavy builds wait for, so the
 * native side only adds the time to the build's sums; it emits the devtools actions when the
 * build ends.
 */
function settle(call: CallClock, ctx: JsSelfTimeRecorder, hookIndex: number) {
  inFlight -= 1;
  if (inFlight === 0) {
    scheduleStop();
  }
  ctx.recordJsSelfTime(hookIndex, Math.min(Math.round(call.ms * 1000), U32_MAX));
}

/**
 * Wraps a binding hook function — `(ctx, ...args) => result`, the function Rust calls — so each
 * call adds its JS thread time through `ctx.recordJsSelfTime` before its result reaches Rust.
 * The time includes Rolldown's own conversion of the arguments and the result.
 */
export function measureJsSelfTime<T extends (...args: any[]) => unknown>(
  hook: JsSelfTimeHook,
  fn: T,
): T {
  const hookIndex = JS_SELF_TIME_HOOKS.indexOf(hook);
  return function (this: unknown, ...args: any[]) {
    const ctx = args[0] as JsSelfTimeRecorder;
    const call: CallClock = { ms: 0 };
    inFlight += 1;
    startHook();
    const caller = current;
    switchTo(call);
    let result: unknown;
    try {
      result = fn.apply(this, args);
    } catch (error) {
      switchTo(caller);
      settle(call, ctx, hookIndex);
      throw error;
    }
    switchTo(caller);
    if (isPromiseLike(result)) {
      return Promise.resolve(result).then(
        (value) => {
          settle(call, ctx, hookIndex);
          return value;
        },
        (error: unknown) => {
          settle(call, ctx, hookIndex);
          throw error;
        },
      );
    }
    settle(call, ctx, hookIndex);
    return result;
  } as T;
}
