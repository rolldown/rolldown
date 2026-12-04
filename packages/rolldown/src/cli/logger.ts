import { inspect } from 'node:util';
import { styleText } from '../utils/style-text';

interface Logger {
  log(message: unknown): void;
  success(message: unknown): void;
  warn(message: unknown): void;
  error(message: unknown): void;
}

type Stream = NodeJS.WriteStream | undefined;

interface ErrorLike {
  message?: unknown;
  stack?: unknown;
  cause?: unknown;
}

/**
 * Console logger
 */
export const logger: Logger = process.env.ROLLDOWN_TEST ? createTestingLogger() : createLogger();

function createLogger(): Logger {
  // The browser build has no `process`, and prints without colors.
  const stdout = import.meta.browserBuild ? undefined : process.stdout;
  const stderr = import.meta.browserBuild ? undefined : process.stderr;
  /* oxlint-disable no-console */
  return {
    log: (message) => console.log(format(message, stdout)),
    success: (message) => console.log(`${paint('green', '✔', stdout)} ${format(message, stdout)}`),
    warn: (message) =>
      console.warn(
        `\n${paint(['bgYellow', 'black'], ' WARN ', stderr)} ${format(message, stderr)}\n`,
      ),
    error: (message) =>
      console.error(
        `\n${paint(['bgRed', 'black'], ' ERROR ', stderr)} ${format(message, stderr)}\n`,
      ),
  };
  /* oxlint-enable no-console */
}

function paint(style: Parameters<typeof styleText>[0], text: string, stream: Stream): string {
  return styleText(style, text, { stream });
}

// Text in backticks is code. It shows in cyan, or keeps its backticks when colors are off.
function format(message: unknown, stream: Stream): string {
  const text = isError(message) ? formatError(message, stream) : toText(message);
  return text.replace(/`([^`\n]+)`/g, (code, inner: string) => {
    const colored = paint('cyan', inner, stream);
    return colored === inner ? code : colored;
  });
}

// An error from another realm fails `instanceof Error`, so look for its stack instead.
function isError(value: unknown): value is ErrorLike {
  return typeof (value as ErrorLike | null)?.stack === 'string';
}

function toText(value: unknown): string {
  if (typeof value === 'string') return value;
  return import.meta.browserBuild ? String(value) : inspect(value);
}

// The message and stack frames of the error, then of each `cause`, one level deeper. A cause seen
// before ends the chain.
function formatError(error: ErrorLike, stream: Stream): string {
  const parts: string[] = [];
  const seen = new Set<unknown>();
  let current: unknown = error;
  while (current && !seen.has(current)) {
    seen.add(current);
    const { message, cause } = current as ErrorLike;
    const level = parts.length;
    const prefix = level > 0 ? `${'  '.repeat(level)}[cause]: ` : '';
    const indent = '  '.repeat(level + 1);
    let part = `${prefix}${toText(message ?? current)}\n`;
    for (const frame of stackFrames(current as ErrorLike)) {
      part += `\n${indent}  ${formatFrame(frame.trim(), stream)}`;
    }
    parts.push(part);
    current = cause;
  }
  return parts.join('\n\n');
}

// V8 starts a stack with the error's `toString()`, then the frames. Drop exactly that start. A stack
// that starts some other way, e.g. after its message changed, is kept whole, so no frame is lost or
// printed twice.
function stackFrames(error: ErrorLike): string[] {
  const { stack } = error;
  if (typeof stack !== 'string') return [];
  const header = Error.prototype.toString.call(error);
  if (stack === header) return [];
  return (stack.startsWith(`${header}\n`) ? stack.slice(header.length + 1) : stack).split('\n');
}

function formatFrame(frame: string, stream: Stream): string {
  return frame
    .replace(/^at +/, (at) => paint('gray', at, stream))
    .replace(/\((.+)\)/, (_, location: string) => `(${paint('cyan', location, stream)})`);
}

function createTestingLogger(): Logger {
  const ret = Object.create(null);
  for (const type of ['log', 'success', 'warn', 'error']) {
    // Use a wrapper function to allow spying in tests
    // oxlint-disable-next-line no-console
    ret[type] = (...args: unknown[]) => console.log(...args);
  }
  return ret;
}
