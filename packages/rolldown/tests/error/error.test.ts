import nodePath from 'node:path';
import type { InputOptions, OutputOptions, Plugin, RolldownLog } from 'rolldown';
import { build as rolldownBuild, rolldown } from 'rolldown';
import { viteReporterPlugin } from 'rolldown/experimental';
import { isWasiTest, sleep } from 'rolldown-tests/utils';
import { describe, expect, onTestFinished, test, vi } from 'vitest';
import { aggregateBindingErrorsIntoJsError } from '../../src/utils/error';

async function buildWithPlugin(plugin: Plugin) {
  try {
    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [plugin],
    });
    await build.write({});
  } catch (e) {
    return e as Error;
  }
}

describe('Plugin renderError hook', () => {
  test('calls renderError with the rendering error', async () => {
    const renderErrorFn = vi.fn();
    const renderChunkFn = vi.fn();
    const error = await buildWithPlugin({
      name: 'test',
      renderStart() {
        renderChunkFn();
        throw new Error('renderStart error');
      },
      renderError: (error) => {
        renderErrorFn();
        expect(error!.message).toContain('renderStart error');
      },
    });
    expect(error!.message).toContain('renderStart error');
    expect(renderErrorFn).toHaveBeenCalledTimes(1);
  });

  test('preserves rendering and renderError failures', async () => {
    const error = await buildWithPlugin({
      name: 'test',
      renderStart() {
        this.error({ code: 'PRIMARY_FAILURE', message: 'rendering failed' });
      },
      renderError() {
        throw new Error('cleanup failed');
      },
    });
    expect(error).toMatchObject({
      message: expect.stringMatching(/rendering failed[\s\S]*cleanup failed/),
      errors: [{ message: 'rendering failed' }, { message: 'cleanup failed' }],
    });
  });
});

test('Plugin renderError hook waits for an async handler', async () => {
  let finished = false;
  await buildWithPlugin({
    name: 'test',
    renderStart() {
      throw new Error('renderStart error');
    },
    async renderError() {
      await sleep(50);
      finished = true;
    },
  });
  expect(finished).toBe(true);
});

test('Plugin renderError hook reports an async rejection', async () => {
  const error = await buildWithPlugin({
    name: 'test',
    renderStart() {
      throw new Error('renderStart error');
    },
    async renderError() {
      await Promise.resolve();
      throw new Error('renderError error');
    },
  });
  expect(error!.message).toContain('renderError error');
});

test('Plugin renderStart hook reports an async rejection', async () => {
  const error = await buildWithPlugin({
    name: 'test',
    async renderStart() {
      await Promise.resolve();
      throw new Error('renderStart error');
    },
  });
  expect(error!.message).toContain('renderStart error');
});

describe('Plugin buildEnd hook', async () => {
  test('call buildEnd hook with error', async () => {
    const buildEndFn = vi.fn();
    const error = await buildWithPlugin({
      name: 'test',
      buildStart() {
        throw new Error('buildStart error');
      },
      buildEnd: (error) => {
        buildEndFn();
        expect(error!.message).toContain('buildStart error');
      },
    });
    expect(error!.message).toContain('buildStart error');
    expect(buildEndFn).toHaveBeenCalledTimes(1);
  });

  test('call buildEnd hook without error', async () => {
    const buildEndFn = vi.fn();
    const error = await buildWithPlugin({
      name: 'test',
      buildEnd: (error) => {
        buildEndFn();
        expect(error).toBeUndefined();
      },
    });
    expect(error).toBeUndefined();
    expect(buildEndFn).toHaveBeenCalledTimes(1);
  });

  test('preserves the build failure when buildEnd also fails', async () => {
    const buildEndFn = vi.fn();
    const error = await buildWithPlugin({
      name: 'test',
      buildStart() {
        this.error('build failed');
      },
      async buildEnd(error) {
        buildEndFn(error?.message);
        throw new Error('buildEnd failed');
      },
    });

    expect(buildEndFn).toHaveBeenCalledExactlyOnceWith(expect.stringContaining('build failed'));
    expect(error).toMatchObject({
      message: expect.stringMatching(/build failed[\s\S]*buildEnd failed/),
      errors: [{ message: 'build failed' }, { message: 'buildEnd failed' }],
    });
  });
});

describe('Plugin closeBundle hook', async () => {
  test('call closeBundle hook if has error', async () => {
    const closeBundleFn = vi.fn();
    const error = await buildWithPlugin({
      name: 'test',
      load() {
        throw new Error('load error');
      },
      closeBundle: () => {
        closeBundleFn();
      },
    });
    expect(error!.message).toContain('load error');
    expect(closeBundleFn).toHaveBeenCalledTimes(1);
  });

  test('call closeBundle hook once if has error and the bundle is closed', async () => {
    const closeBundleFn = vi.fn();
    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          load() {
            throw new Error('load error');
          },
          closeBundle: closeBundleFn,
        },
      ],
    });
    await expect(build.write({})).rejects.toThrow('load error');
    await build.close();
    expect(closeBundleFn).toHaveBeenCalledTimes(1);
  });

  test('call closeBundle hook once if build() fails', async () => {
    const closeBundleFn = vi.fn();
    await expect(
      rolldownBuild({
        input: './main.js',
        cwd: import.meta.dirname,
        write: false,
        plugins: [
          {
            name: 'test',
            load() {
              throw new Error('load error');
            },
            closeBundle: closeBundleFn,
          },
        ],
      }),
    ).rejects.toThrow('load error');
    expect(closeBundleFn).toHaveBeenCalledTimes(1);
  });

  test('preserves the build failure when closeBundle fails', async () => {
    const closeArguments: (Error | undefined)[] = [];
    await expect(
      rolldownBuild({
        input: './main.js',
        cwd: import.meta.dirname,
        write: false,
        plugins: [
          {
            name: 'test',
            buildStart() {
              this.error('build failed');
            },
            closeBundle(error) {
              closeArguments.push(error);
              throw new Error('cleanup failed');
            },
          },
        ],
      }),
    ).rejects.toMatchObject({
      errors: [{ message: 'build failed' }],
    });
    expect(closeArguments).toEqual([
      expect.objectContaining({ message: expect.stringContaining('build failed') }),
      undefined,
    ]);
  });

  test('preserves the render failure when closeBundle fails in finally', async () => {
    const closeBundle = vi.fn(() => {
      throw new Error('cleanup failed');
    });
    const bundle = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          renderChunk() {
            this.error('render failed');
          },
          closeBundle,
        },
      ],
    });
    async function generateAndClose() {
      try {
        await bundle.generate();
      } finally {
        await bundle.close();
      }
    }
    await expect(generateAndClose()).rejects.toThrow('render failed');
    expect(closeBundle).toHaveBeenCalledTimes(1);
  });

  test('preserves a throwing onLog when closeBundle fails', async () => {
    await expect(
      rolldownBuild({
        input: './main.js',
        cwd: import.meta.dirname,
        write: false,
        onLog(_level, log) {
          if (log.code === 'UNRESOLVED_IMPORT') throw new Error('onLog failed');
        },
        plugins: [
          {
            name: 'test',
            load: () => 'import "missing-package";',
            closeBundle() {
              throw new Error('cleanup failed');
            },
          },
        ],
      }),
    ).rejects.toThrow('onLog failed');
  });

  test('preserves a failed output alongside an overlapping successful output', async () => {
    let startFailedOutput!: () => void;
    const failedOutputStarted = new Promise<void>((resolve) => (startFailedOutput = resolve));
    let releaseFailedOutput!: () => void;
    const waitForSuccessfulOutput = new Promise<void>((resolve) => (releaseFailedOutput = resolve));
    const bundle = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          async renderStart(options) {
            if (options.format === 'es') {
              startFailedOutput();
              await waitForSuccessfulOutput;
              throw new Error('render failed');
            }
          },
          closeBundle() {
            throw new Error('cleanup failed');
          },
        },
      ],
    });
    const failedOutput = bundle.generate({ format: 'es' });
    await failedOutputStarted;
    const successfulOutput = bundle.generate({ format: 'cjs' }).finally(releaseFailedOutput);
    await expect(
      Promise.all([failedOutput, successfulOutput]).finally(() => bundle.close()),
    ).rejects.toThrow('render failed');
    await expect(successfulOutput).resolves.toBeDefined();
  });

  test('preserves an invalid output option error after a successful output', async () => {
    const bundle = await rolldown({
      input: ['./main.js', './main.cjs'],
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          closeBundle() {
            throw new Error('cleanup failed');
          },
        },
      ],
    });
    const outputs = bundle.generate().then(() => bundle.generate({ codeSplitting: false }));
    await expect(outputs.finally(() => bundle.close())).rejects.toThrow(
      'multiple inputs are not supported',
    );
  });

  test('reports a failed closeBundle when close refuses calls made before and after it', async () => {
    const bundle = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          closeBundle() {
            throw new Error('cleanup failed');
          },
        },
      ],
    });
    await bundle.generate();
    const calledBeforeClose = bundle.generate();
    const closed = bundle.close();
    await Promise.all([
      expect(calledBeforeClose).rejects.toThrow('ALREADY_CLOSED'),
      expect(bundle.generate()).rejects.toThrow('ALREADY_CLOSED'),
      expect(closed).rejects.toThrow('cleanup failed'),
    ]);
  });

  test('call closeBundle hook with error argument when build fails', async () => {
    let receivedError: Error | undefined;
    const error = await buildWithPlugin({
      name: 'test',
      load() {
        throw new Error('load error');
      },
      closeBundle(error) {
        receivedError = error;
      },
    });
    expect(error!.message).toContain('load error');
    expect(receivedError).toBeDefined();
    expect(receivedError!.message).toContain('load error');
  });

  test('call closeBundle hook without error argument when build succeeds', async () => {
    let receivedError: Error | undefined = new Error('should be cleared');
    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          closeBundle(error) {
            receivedError = error;
          },
        },
      ],
    });
    await build.generate();
    await build.close();
    expect(receivedError).toBeUndefined();
  });

  test('call closeBundle with bundle close', async () => {
    const closeBundleFn = vi.fn();
    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          closeBundle: () => {
            closeBundleFn();
          },
        },
      ],
    });
    await build.generate();
    await build.close();
    expect(closeBundleFn).toHaveBeenCalledTimes(1);
  });

  test('should error at generate if bundle already closed', async () => {
    try {
      const build = await rolldown({
        input: './main.js',
        cwd: import.meta.dirname,
      });
      await build.close();
      await build.write();
    } catch (error: any) {
      expect(error.message).toMatchInlineSnapshot(
        `
        "[ALREADY_CLOSED] Bundle is already closed, no more calls to "generate" or "write" are allowed.
        "
      `,
      );
    }
  });
});

test('call transformContext error', async () => {
  const error = await buildWithPlugin({
    name: 'test',
    transform() {
      this.error('transform hook error');
    },
  });
  expect(error!.message).toContain('transform hook error');
});

// Under the wasm binding the plugin error is reconstructed as a plain `Error`, losing its `url`.
test.skipIf(isWasiTest)('includes the url of a plugin error in the message', async () => {
  const error: any = await buildWithPlugin({
    name: 'test',
    transform() {
      this.error({ message: 'transform hook error', url: 'https://example.com/docs' });
    },
  });
  expect(error.message).toContain('transform hook error\nhttps://example.com/docs');
  // Same as Rollup, the error object itself keeps the url out of its message.
  expect(error.errors[0].message).toBe('transform hook error');
  expect(error.errors[0].url).toBe('https://example.com/docs');
});

test('shows the file of `loc` for a plugin error in another file', async () => {
  const mainId = nodePath.join(import.meta.dirname, 'main.js');
  const error: any = await buildWithPlugin({
    name: 'test',
    transform(_code, id) {
      if (id !== mainId) return;
      throw Object.assign(new Error('transform hook error'), {
        loc: { file: '/imported.css', line: 4, column: 13 },
      });
    },
  });
  expect(error.message).toContain('[plugin test] /imported.css:4:13\n');
  // Same as Rollup, `id` is the module being transformed.
  expect(error.errors[0].id).toBe(mainId);
});

test('prints the url of a plugin warning', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  try {
    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
      plugins: [
        {
          name: 'test',
          transform() {
            this.warn({ message: 'transform hook warning', url: 'https://example.com/docs' });
          },
        },
      ],
    });
    await build.generate();
    await build.close();
    expect(warn).toHaveBeenCalledWith(
      '(test plugin) transform hook warning\nhttps://example.com/docs',
    );
  } finally {
    warn.mockRestore();
  }
});

// #4141
// Under the wasm binding the `structuredClone` failure degrades to a plain `Error`, losing the `DataCloneError` name.
test.skipIf(isWasiTest)('should print original error if it can not be assigned', async () => {
  const error = await buildWithPlugin({
    name: 'test',
    transform() {
      const proxy = new Proxy({ a: 1 }, {});
      structuredClone(proxy);
    },
  });
  expect(error!.message).toContain('DataCloneError: #<Object> could not be cloned');
});

describe('Error output format', () => {
  test('should correctly output the custom error defined on the rust side', async () => {
    try {
      const build = await rolldown({
        input: './error.js',
        cwd: import.meta.dirname,
      });
      await build.write();
    } catch (error: any) {
      expect(removeAnsiColors(error.message)).toMatchSnapshot();
    }
  });

  test('bundler initialize error occurs', async () => {
    try {
      const build = await rolldown({
        input: './main.js',
        cwd: import.meta.dirname,
        transform: {
          target: 'es5',
        },
      });
      await build.write({});
    } catch (error: any) {
      expect(removeAnsiColors(error.message)).toMatchSnapshot();
    }
  });

  // Output-option callbacks skip the plugin hook normalizer, so a thrown
  // `undefined`/`null` reaches the summary formatter verbatim and must not make it throw.
  test.each([
    ['undefined', undefined],
    ['null', null],
  ])('summarizes a %s thrown by an output-option callback', async (label, thrown) => {
    // WASI reconstructs callback failures as Errors, so exercise the nullish formatter directly.
    const formatted = aggregateBindingErrorsIntoJsError([
      { type: 'JsError', field0: thrown as unknown as Error },
    ]);
    expect(formatted.message).toContain(`Error: ${label}`);

    const build = await rolldown({
      input: './main.js',
      cwd: import.meta.dirname,
    });
    try {
      const error: any = await build
        .generate({
          entryFileNames: () => {
            throw thrown;
          },
        })
        .then(
          () => undefined,
          (e: unknown) => e,
        );
      expect(error).toBeInstanceOf(Error);
      expect(error.message).not.toContain('Cannot convert undefined or null to object');
      expect(error.message).toContain('Build failed with 1 error');
      expect(error.message).toContain(`Error: ${label}`);
      expect(error.errors).toHaveLength(1);
      if (!isWasiTest) {
        // Native preserves the exact thrown value; WASI reconstructs it as an Error.
        expect(error.errors[0]).toBe(thrown);
      }
    } finally {
      await build.close();
    }
  });

  test('preserves structured plugin error metadata', async () => {
    const cause = Object.assign(new RangeError('nested plugin cause'), {
      nestedMarker: 17,
    });
    const original = Object.assign(new TypeError('plugin metadata failure'), {
      cause,
      code: 'USER_PLUGIN_CODE',
      customMarker: 'retained',
    });
    const build = await rolldown({
      input: 'entry',
      plugins: [
        {
          name: 'error-metadata-probe',
          resolveId(id) {
            if (id === 'entry') return '\0entry';
          },
          load(id) {
            if (id === '\0entry') return 'export default 1';
          },
          transform(_code, id) {
            if (id === '\0entry') throw original;
          },
        },
      ],
    });

    try {
      const failure = await build.generate().catch((error: unknown) => error);
      const [pluginError] = (failure as { errors?: unknown[] }).errors ?? [];
      expect(pluginError).toBe(original);
      expect(pluginError).toMatchObject({
        code: 'PLUGIN_ERROR',
        pluginCode: 'USER_PLUGIN_CODE',
        plugin: 'error-metadata-probe',
        hook: 'transform',
        id: '\0entry',
        customMarker: 'retained',
      });
      expect(original.stack).toContain('plugin metadata failure');
      expect(original.cause).toBe(cause);
      expect(original.cause).toMatchObject({
        name: 'RangeError',
        message: 'nested plugin cause',
        nestedMarker: 17,
      });
    } finally {
      await build.close();
    }
  });
});

// https://github.com/rolldown/rolldown/issues/12472
describe('Warnings of a failed build', () => {
  const directive = `'use client';\n`;
  const missingExport = {
    'entry.js': `${directive}import { foo } from './dep.js';\nconsole.log(foo);\n`,
    'dep.js': 'export const bar = 1;\n',
  };
  const valid = { 'entry.js': `${directive}export const value = 42;\n` };

  type Case = {
    files: Record<string, string>;
    plugins?: InputOptions['plugins'];
    onLog?: (log: RolldownLog) => void;
    output?: OutputOptions;
    write?: boolean;
    external?: InputOptions['external'];
    experimental?: InputOptions['experimental'];
  };

  // Returns what `onLog` got, followed by the errors of the build.
  async function failingBuild({
    files,
    plugins,
    onLog,
    output,
    write,
    external,
    experimental,
  }: Case) {
    const events: string[] = [];
    const bundle = await rolldown({
      input: './entry.js',
      external,
      experimental,
      onLog(level, log) {
        events.push(`${level} ${log.code ?? log.message.trim().split('\n')[0]}`);
        onLog?.(log);
      },
      plugins: [
        {
          name: 'files',
          resolveId: (id) => (id.slice(2) in files ? id.slice(2) : undefined),
          load: (id) => files[id],
        },
        plugins,
      ],
    });
    onTestFinished(() => bundle.close());
    const error = await (
      write
        ? bundle.write({ dir: `${import.meta.dirname}/dist`, ...output })
        : bundle.generate(output)
    ).then(
      () => expect.unreachable(),
      (error) => error,
    );
    return [...events, ...error.errors.map((e: any) => `error ${e.code ?? e.message}`)];
  }

  test.each<Case & { cause: string; code: string }>([
    { cause: 'a missing export', code: 'MISSING_EXPORT', files: missingExport },
    {
      cause: 'an unresolved import in another module',
      code: 'UNRESOLVED_IMPORT',
      files: {
        'entry.js': `${directive}import './dep.js';\n`,
        'dep.js': `import './absent.js';\n`,
      },
    },
    {
      cause: 'an unresolved import in the same module',
      code: 'UNRESOLVED_IMPORT',
      files: { 'entry.js': `${directive}import './absent.js';\n` },
    },
    {
      cause: 'a syntax error in another module',
      code: 'PARSE_ERROR',
      files: { 'entry.js': `${directive}import './dep.js';\n`, 'dep.js': 'export const = 1;\n' },
    },
    {
      cause: 'an assignment to an import in the same module',
      code: 'ASSIGN_TO_IMPORT',
      files: { 'entry.js': `${directive}import { a } from './dep.js';\na = 1;\n`, 'dep.js': '' },
    },
    {
      cause: '`output.exports`',
      code: 'INVALID_EXPORT_OPTION',
      files: valid,
      output: { exports: 'none' },
    },
    ...['moduleParsed', 'buildEnd', 'renderChunk', 'generateBundle', 'writeBundle'].map((hook) => ({
      cause: `a \`${hook}\` hook`,
      code: 'PLUGIN_ERROR',
      files: valid,
      plugins: {
        name: 'test',
        [hook]() {
          throw new Error('hook failed');
        },
      },
      write: hook === 'writeBundle',
    })),
  ])('are sent once before the error of $cause', async ({ code, ...options }) => {
    expect(await failingBuild(options)).toStrictEqual([
      'warn MODULE_LEVEL_DIRECTIVE',
      `error ${code}`,
    ]);
  });

  test('include the warnings about options and plugins', async () => {
    const events = await failingBuild({
      files: missingExport,
      plugins: { name: 'node-resolve' },
      output: { codeSplitting: { minSize: 1 } },
    });
    expect(events).toStrictEqual([
      'warn MODULE_LEVEL_DIRECTIVE',
      'warn INVALID_OPTION',
      'warn PREFER_BUILTIN_FEATURE',
      'error MISSING_EXPORT',
    ]);
  });

  test('are sent when `onLog` throws on a warning of a native `writeBundle` hook', async () => {
    const events = await failingBuild({
      files: valid,
      plugins: [
        { name: 'node-resolve' },
        viteReporterPlugin({
          root: import.meta.dirname,
          isTty: false,
          isLib: false,
          assetsDir: 'assets',
          chunkLimit: 0,
          warnLargeChunks: true,
          reportCompressedSize: false,
        }),
      ],
      onLog({ code }) {
        if (!code) throw new Error('onLog failed');
      },
      write: true,
    });
    expect(events).toStrictEqual([
      'warn (!) Some chunks are larger than 0 kB after minification. Consider:',
      'warn MODULE_LEVEL_DIRECTIVE',
      'warn PREFER_BUILTIN_FEATURE',
      'error onLog failed',
    ]);
  });

  test('stop at the first one that `onLog` throws on, and keep the build error', async () => {
    const events = await failingBuild({
      files: missingExport,
      plugins: { name: 'node-resolve' },
      onLog() {
        throw new Error('onLog failed');
      },
    });
    expect(events).toStrictEqual(['warn MODULE_LEVEL_DIRECTIVE', 'error MISSING_EXPORT']);
  });

  test('are sent before buildEnd and closeBundle', async () => {
    const order: string[] = [];
    const events = await failingBuild({
      files: { 'entry.js': `${directive}import './absent.js';\n` },
      plugins: {
        name: 'order',
        buildEnd() {
          order.push('buildEnd');
        },
        closeBundle() {
          order.push('closeBundle');
        },
      },
      onLog() {
        order.push('onLog');
      },
    });
    expect(events).toStrictEqual(['warn MODULE_LEVEL_DIRECTIVE', 'error UNRESOLVED_IMPORT']);
    expect(order).toStrictEqual(['onLog', 'buildEnd', 'closeBundle']);
  });

  test('are sent before renderError', async () => {
    const order: string[] = [];
    const events = await failingBuild({
      files: valid,
      plugins: {
        name: 'order',
        renderStart() {
          throw new Error('renderStart failed');
        },
        renderError() {
          order.push('renderError');
        },
      },
      onLog() {
        order.push('onLog');
      },
    });
    expect(events).toStrictEqual(['warn MODULE_LEVEL_DIRECTIVE', 'error PLUGIN_ERROR']);
    expect(order).toStrictEqual(['onLog', 'renderError']);
  });

  test('include the warnings from lowering importDefer before its errors', async () => {
    const messages: string[] = [];
    const events = await failingBuild({
      files: { 'entry.js': "import defer * as ext from 'ext';\next.foo = 1;\n" },
      external: ['ext'],
      experimental: { importDefer: true },
      output: { format: 'iife', name: 'Bundle' },
      onLog(log) {
        messages.push(log.message);
      },
    });
    expect(events).toStrictEqual(['warn UNSUPPORTED_FEATURE', 'error ASSIGN_TO_IMPORT']);
    expect(messages.join('\n')).toContain('The deferred phase is removed here.');
  });
});

// oxlint-disable no-control-regex
function removeAnsiColors(str: string) {
  return str.replace(/\x1b\[[0-9;]*m/g, '');
}
