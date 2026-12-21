import { build, rolldown, type InputOptions, type LogLevel, type RolldownLog } from 'rolldown';
import { scan } from 'rolldown/experimental';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { MockInstance } from 'vitest';

// The warnings about options go through the same path as every other log: plugins' `onLog`
// hooks, then the `onLog` / `onwarn` options, filtered by `logLevel`.

const input = './build-api/main.js';
const cwd = import.meta.dirname;

let consoleSpy: MockInstance<typeof console.warn>;

beforeEach(() => {
  consoleSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
});

afterEach(() => {
  consoleSpy.mockRestore();
});

function collectLogs() {
  const logs: { level: LogLevel; code: string | undefined; message: string }[] = [];
  const onLog: InputOptions['onLog'] = (level, log) => {
    logs.push({ level, code: log.code, message: log.message });
  };
  return { logs, onLog };
}

async function generate(inputOptions: InputOptions, outputOptions: object = {}) {
  const bundle = await rolldown({ input, cwd, ...inputOptions });
  try {
    await bundle.generate(outputOptions);
  } finally {
    await bundle.close();
  }
}

test('passes unknown keys and invalid values to `onLog` as separate warnings', async () => {
  const { logs, onLog } = collectLogs();
  // @ts-expect-error -- the key is invalid on purpose
  await generate({ onLog, foo: 1 }, { bar: 1, hoistTransitiveImports: true });
  expect(logs).toStrictEqual([
    {
      level: 'warn',
      code: 'UNKNOWN_OPTION',
      message:
        'Unknown input options (1 issue found)\n- For the "foo". Invalid key: Expected never but received "foo". ',
    },
    {
      level: 'warn',
      code: 'UNKNOWN_OPTION',
      message:
        'Unknown output options (1 issue found)\n- For the "bar". Invalid key: Expected never but received "bar". ',
    },
    {
      level: 'warn',
      code: 'INVALID_OPTION',
      message:
        'Invalid output options (1 issue found)\n- For the "hoistTransitiveImports". Invalid type: Expected false but received true. ',
    },
  ]);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('reports input option warnings with the options returned by the `options` hooks', async () => {
  const { logs, onLog } = collectLogs();
  await generate({
    // @ts-expect-error -- the key is invalid on purpose
    foo: 1,
    plugins: [
      {
        name: 'set-on-log',
        options(options) {
          return { ...options, onLog };
        },
      },
    ],
  });
  expect(logs.map((log) => log.code)).toStrictEqual(['UNKNOWN_OPTION']);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('passes deprecated and ignored output options to `onLog`', async () => {
  const { logs, onLog } = collectLogs();
  await generate(
    { onLog },
    { legalComments: 'inline', codeSplitting: true, inlineDynamicImports: true },
  );
  expect(logs).toStrictEqual([
    {
      level: 'warn',
      code: 'DEPRECATED_FEATURE',
      message: '`legalComments` option is deprecated, please use `comments.legal` instead.',
    },
    {
      level: 'warn',
      code: 'INVALID_OPTION',
      message: '`inlineDynamicImports` option is ignored because `codeSplitting: true` is set.',
    },
  ]);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('passes the `experimental.strictExecutionOrder` deprecation to `onLog` once', async () => {
  const { logs, onLog } = collectLogs();
  // @ts-expect-error -- the option was moved to `output.strictExecutionOrder`
  await generate({ onLog, experimental: { strictExecutionOrder: true } });
  expect(logs).toStrictEqual([
    {
      level: 'warn',
      code: 'DEPRECATED_FEATURE',
      message:
        '`experimental.strictExecutionOrder` has been stabilized and moved to `output.strictExecutionOrder`. Please update your configuration.',
    },
  ]);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('passes the ignored `watch` option of `build()` to `onLog`', async () => {
  const { logs, onLog } = collectLogs();
  await build({ input, cwd, write: false, watch: {}, onLog });
  expect(logs).toStrictEqual([
    {
      level: 'warn',
      code: 'INVALID_OPTION',
      message:
        '`watch` option is ignored because `build()` does not support watch mode. Please use the `watch()` API instead.',
    },
  ]);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('passes option warnings of `scan()` to `onLog`', async () => {
  const { logs, onLog } = collectLogs();
  // @ts-expect-error -- the keys are invalid on purpose
  await scan({ input, cwd, onLog, foo: 1 }, { bar: 1 });
  expect(logs.map((log) => [log.code, log.message.split('\n')[0]])).toStrictEqual([
    ['UNKNOWN_OPTION', 'Unknown input options (1 issue found)'],
    ['UNKNOWN_OPTION', 'Unknown output options (1 issue found)'],
  ]);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('passes option warnings to `onwarn`', async () => {
  const codes: (string | undefined)[] = [];
  await generate(
    {
      // @ts-expect-error -- the key is invalid on purpose
      foo: 1,
      onwarn(warning) {
        codes.push(warning.code);
      },
    },
    { legalComments: 'inline' },
  );
  expect(codes).toStrictEqual(['UNKNOWN_OPTION', 'DEPRECATED_FEATURE']);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test("passes option warnings to plugins' `onLog` hooks, which can filter them", async () => {
  const codes: (string | undefined)[] = [];
  await generate(
    {
      // @ts-expect-error -- the key is invalid on purpose
      foo: 1,
      plugins: [
        {
          name: 'filter',
          onLog(_level, log: RolldownLog) {
            codes.push(log.code);
            return false;
          },
        },
      ],
    },
    { legalComments: 'inline' },
  );
  expect(codes).toStrictEqual(['UNKNOWN_OPTION', 'DEPRECATED_FEATURE']);
  expect(consoleSpy).not.toHaveBeenCalled();
});

test('hides option warnings with `logLevel: "silent"`', async () => {
  // An unknown key, and an option that was moved to `output.strictExecutionOrder`.
  const invalidOptions: object = { foo: 1, experimental: { strictExecutionOrder: true } };
  await generate(
    { logLevel: 'silent', ...invalidOptions },
    { legalComments: 'inline', codeSplitting: true, inlineDynamicImports: true },
  );
  await build({ input, cwd, write: false, watch: {}, logLevel: 'silent' });
  expect(consoleSpy).not.toHaveBeenCalled();
});

test.each(['onLog', 'onwarn'])(
  'prints the warning about an `%s` that is not a function',
  async (key) => {
    await generate({ [key]: 'not a function' });
    expect(consoleSpy).toHaveBeenCalledWith(expect.stringContaining(`For the "${key}".`));
  },
);
