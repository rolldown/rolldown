import { type OutputOptions, rolldown } from 'rolldown';
import { afterEach, expect, test, vi } from 'vitest';

afterEach(() => {
  vi.restoreAllMocks();
});

test('warns about a misplaced top-level define', async () => {
  const warn = vi.spyOn(console, 'warn');
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
    // @ts-expect-error define belongs under transform
    define: { FLAG: 'true' },
  });
  await bundle.close();
  expect(warn).toHaveBeenCalledWith(
    expect.stringContaining('Invalid key: Expected never but received "define"'),
  );
});

test('validate input option', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  await rolldown({
    // @ts-ignore invalid value
    input: 1,
    cwd: import.meta.dirname,
    // @ts-ignore invalid key
    foo: 'bar',
    resolve: {
      // @ts-ignore nested invalid key
      foo: 'bar',
    },
    watch: {
      // @ts-ignore
      chokidar: {},
    },
    experimental: {
      devMode: {},
    },
  });
  expect(consoleSpy.mock.calls).toStrictEqual([
    [
      `Unknown input options (3 issues found)\n- For the "resolve.foo". Invalid key: Expected never but received "foo". \n- For the "watch.chokidar". The "watch.chokidar" option is deprecated, please use "watch.watcher" instead of it. \n- For the "foo". Invalid key: Expected never but received "foo". `,
    ],
    [
      `Invalid input options (1 issue found)\n- For the "input". Invalid type: Expected (string | Array | Object) but received 1. `,
    ],
  ]);
});

test('validate output option', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  await bundle.write({
    // @ts-ignore  invalid key
    foo: 'bar',
    hoistTransitiveImports: false,
  });
  expect(consoleSpy).toHaveBeenCalledWith(
    `Unknown output options (1 issue found)\n- For the "foo". Invalid key: Expected never but received "foo". `,
  );
});

test('requires RegExp for mangleProps include', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  await expect(
    bundle.generate({
      minify: {
        mangleProps: {
          // @ts-ignore invalid value
          include: '^_',
        },
      },
    }),
  ).rejects.toThrow();
  expect(consoleSpy).toHaveBeenCalledWith(
    expect.stringContaining('Invalid type: Expected RegExp but received "^_"'),
  );
});

test('give a warning for hoistTransitiveImports: true', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  await bundle.write({
    // @ts-ignore  invalid value
    hoistTransitiveImports: true,
  });
  expect(consoleSpy).toHaveBeenCalledWith(
    `Invalid output options (1 issue found)\n- For the "hoistTransitiveImports". Invalid type: Expected false but received true. `,
  );
});

test('requires a string for codeSplitting group debugName', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  try {
    await bundle.generate({
      codeSplitting: {
        groups: [
          {
            // @ts-ignore invalid value
            debugName: 1,
            name: 'group',
          },
        ],
      },
    });
    expect(consoleSpy).toHaveBeenCalledWith(
      expect.stringContaining('For the "codeSplitting.groups.0.debugName"'),
    );
    expect(consoleSpy).toHaveBeenCalledWith(
      expect.stringContaining('Invalid type: Expected string but received 1'),
    );
  } finally {
    await bundle.close();
  }
});

test('requires devtools.sessionId to be one path segment', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  for (const sessionId of ['../x', 'a/b', '', '.']) {
    consoleSpy.mockClear();
    const bundle = await rolldown({
      input: './build-api/main.js',
      cwd: import.meta.dirname,
      devtools: { sessionId },
    });
    try {
      expect(consoleSpy).toHaveBeenCalledWith(
        expect.stringContaining('For the "devtools.sessionId". Expected one path segment'),
      );
      // The warning alone would still let the build write outside `node_modules/.rolldown`.
      await expect(bundle.generate()).rejects.toThrow(
        'Invalid value for option "devtools.sessionId"',
      );
    } finally {
      await bundle.close();
    }
  }
});

test('rejects an unknown devtools.mode', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  // 'metrics' was the old name of 'report'.
  for (const mode of ['metrics', 'markdown']) {
    consoleSpy.mockClear();
    const bundle = await rolldown({
      input: './build-api/main.js',
      cwd: import.meta.dirname,
      // @ts-expect-error -- the value is invalid on purpose
      devtools: { mode },
    });
    try {
      expect(consoleSpy).toHaveBeenCalledWith(expect.stringContaining('"devtools.mode"'));
      await expect(bundle.generate()).rejects.toThrow(
        `Invalid value for option "devtools.mode" - expected "full" or "report", got "${mode}".`,
      );
    } finally {
      await bundle.close();
    }
  }
});

test('rejects the reserved devtools.sessionId', async () => {
  const consoleSpy = vi.spyOn(console, 'warn');
  for (const sessionId of [
    'unknown-session',
    'UNKNOWN-SESSION',
    'unKnown-session',
    'unknown-ſession',
    'unknown-seßion',
    'unknown-seẞion',
  ]) {
    consoleSpy.mockClear();
    const bundle = await rolldown({
      input: './build-api/main.js',
      cwd: import.meta.dirname,
      devtools: { sessionId },
    });
    try {
      expect(consoleSpy).toHaveBeenCalledWith(
        expect.stringContaining(
          'For the "devtools.sessionId". "unknown-session" is reserved for devtools events without a session context',
        ),
      );
      await expect(bundle.generate()).rejects.toThrow(
        'is reserved for devtools events without a session context',
      );
    } finally {
      await bundle.close();
    }
  }
});

test('rejects a treeshake.moduleSideEffects rule without test and external', async () => {
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
    treeshake: {
      // @ts-expect-error a rule must set `test` or `external`
      moduleSideEffects: [{ sideEffects: false }],
    },
  });
  try {
    await expect(bundle.generate()).rejects.toThrow(
      'Each rule in `treeshake.moduleSideEffects` must set `test` or `external`.',
    );
  } finally {
    await bundle.close();
  }
});

test('rejects an unknown output.esModule string', async () => {
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  try {
    await expect(
      // @ts-expect-error `esModule` only accepts a boolean or 'if-default-prop'
      bundle.generate({ esModule: 'always' }),
    ).rejects.toThrow('Unknown es module flag: always');
  } finally {
    await bundle.close();
  }
});

test('rejects object-form output.manualChunks without duplicate validation warning', async () => {
  const consoleSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  try {
    const cases: Record<string, string[]>[] = [
      { vendor: ['x'] },
      Object.assign(Object.create(null), { vendor: ['x'] }),
    ];
    for (const manualChunks of cases) {
      consoleSpy.mockClear();
      await expect(
        bundle.generate({
          // @ts-expect-error object form is not supported
          manualChunks,
        }),
      ).rejects.toThrow(
        'Invalid value for "output.manualChunks": the object form is not supported. Use "output.codeSplitting.groups" instead. See https://rolldown.rs/in-depth/manual-code-splitting',
      );
      expect(consoleSpy).not.toHaveBeenCalled();
    }
  } finally {
    consoleSpy.mockRestore();
    await bundle.close();
  }
});

test('rejects non-function output.manualChunks values', async () => {
  const consoleSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
  });
  try {
    const cases: [unknown, string][] = [
      ['vendor', 'string'],
      [123, 'number'],
      [true, 'boolean'],
      [['x'], 'array'],
      [/vendor/, 'object'],
    ];
    for (const [manualChunks, expectedType] of cases) {
      consoleSpy.mockClear();
      await expect(
        bundle.generate({
          // @ts-expect-error invalid value on purpose
          manualChunks,
        }),
      ).rejects.toThrow(
        `Invalid value for "output.manualChunks": expected a function, received ${expectedType}.`,
      );
      expect(consoleSpy).not.toHaveBeenCalled();
    }
  } finally {
    consoleSpy.mockRestore();
    await bundle.close();
  }
});

test('rejects object-form output.manualChunks returned from outputOptions hook', async () => {
  const bundle = await rolldown({
    input: './build-api/main.js',
    cwd: import.meta.dirname,
    plugins: [
      {
        name: 'inject-object-manual-chunks',
        outputOptions(options): OutputOptions {
          return {
            ...options,
            // @ts-expect-error object form is not supported
            manualChunks: { vendor: ['x'] },
          };
        },
      },
    ],
  });
  try {
    await expect(bundle.generate()).rejects.toThrow(
      'Invalid value for "output.manualChunks": the object form is not supported. Use "output.codeSplitting.groups" instead. See https://rolldown.rs/in-depth/manual-code-splitting',
    );
  } finally {
    await bundle.close();
  }
});
