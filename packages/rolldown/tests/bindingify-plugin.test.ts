import { describe, expect, test, vi } from 'vitest';
import { bindingifyPlugin } from '../src/plugin/bindingify-plugin';
import { PluginContextData } from '../src/plugin/plugin-context-data';
import { pluginTimingsRecorderFor } from '../src/utils/plugin-timings';

vi.mock('../src/binding.cjs', async () => {
  const { loadBinding } = await import('./src/load-binding');
  return loadBinding();
});

// These are the arguments the native side supplies. The hooks below only use
// the plain data, so no active native bundler is needed. The context is one of a
// single hook call: `ack()` returns `false`, so each call gets it again.
const ctx = { ack: () => false };
const transformCtx = {};
const opts = { comments: {} };
const chunk = {};
const bundle = { chunks: [], assets: [] };
const code = 'export default 1';
const id = '/entry.js';
const changes = { changes: {}, deleted: new Set() };

const cases = [
  ['buildStart', [ctx, opts], 'ignored', undefined],
  ['buildEnd', [ctx, undefined], 'ignored', undefined],
  ['resolveId', [ctx, 'entry', null, {}], id, { id, normalizeExternalId: false }],
  ['resolveDynamicImport', [ctx, 'entry', null, {}], id, { id }],
  ['load', [ctx, 0, id, undefined], code, { code }],
  ['transform', [transformCtx, code, id, { moduleType: 'js' }, ctx], code, { code }],
  ['moduleParsed', [ctx, id, 0], 'ignored', undefined],
  ['renderStart', [ctx, opts], 'ignored', undefined],
  ['renderChunk', [ctx, code, chunk, opts, { chunks: {} }], code, { code }],
  ['augmentChunkHash', [ctx, chunk], 'hash', 'hash'],
  ['resolveFileUrl', [ctx, {}], 'url', 'url'],
  ['renderError', [ctx, []], 'ignored', undefined],
  ['generateBundle', [ctx, bundle, false, opts], 'ignored', changes],
  ['writeBundle', [ctx, bundle, opts], 'ignored', changes],
  ['closeBundle', [ctx, undefined], 'ignored', undefined],
  ['banner', [ctx, chunk], 'banner', 'banner'],
  ['footer', [ctx, chunk], 'footer', 'footer'],
  ['intro', [ctx, chunk], 'intro', 'intro'],
  ['outro', [ctx, chunk], 'outro', 'outro'],
  ['watchChange', [ctx, id, 'update'], 'ignored', undefined],
  ['hotUpdate', [ctx, { kind: 'update', file: id, modules: [] }], [id], [id]],
  ['closeWatcher', [ctx], 'ignored', undefined],
] as const;

describe.each([false, true])('native hook callbacks with timings=%s', (measureTimings) => {
  test.each(cases)(
    '%s preserves plain returns and awaits async returns',
    async (name, args, value, expected) => {
      const handler = vi.fn((): unknown => value);
      const onLog = vi.fn();
      const plugin = { name: 'test', [name]: handler };
      const binding = bindingifyPlugin(
        plugin,
        {},
        {},
        new PluginContextData(onLog, {}, [plugin], []),
        [],
        onLog,
        'info',
        false,
        measureTimings ? pluginTimingsRecorderFor({}) : undefined,
      );
      const invoke = () => (binding[name] as (...args: any[]) => unknown)(...args);

      // Equality without awaiting is intentional: a Promise here forces the
      // native bridge to allocate handlers even though the hook finished inline.
      expect(invoke()).toEqual(expected);

      handler.mockReturnValueOnce(Promise.resolve(value));
      await expect(invoke()).resolves.toEqual(expected);

      // Await used to assimilate thenables too, including ones without .catch().
      // oxlint-disable-next-line unicorn/no-thenable -- exercise Promise assimilation
      handler.mockReturnValueOnce({ then: (resolve: (value: unknown) => void) => resolve(value) });
      await expect(invoke()).resolves.toEqual(expected);

      // A single hook may alternate between synchronous and asynchronous calls.
      expect(invoke()).toEqual(expected);
      expect(handler).toHaveBeenCalledTimes(4);
    },
  );

  test.each(cases)('%s annotates throws and rejections', async (name, args) => {
    const handler = vi.fn();
    const onLog = vi.fn();
    const plugin = { name: 'test', [name]: handler };
    const binding = bindingifyPlugin(
      plugin,
      {},
      {},
      new PluginContextData(onLog, {}, [plugin], []),
      [],
      onLog,
      'info',
      false,
      measureTimings ? pluginTimingsRecorderFor({}) : undefined,
    );
    const invoke = () => (binding[name] as (...args: any[]) => unknown)(...args);
    const metadata = {
      code: 'PLUGIN_ERROR',
      plugin: 'test',
      hook: name,
      ...(name === 'transform' ? { id } : {}),
    };

    const thrown = new Error('synchronous failure');
    handler.mockImplementationOnce(() => {
      throw thrown;
    });
    expect(invoke).toThrow(thrown);
    expect(thrown).toMatchObject(metadata);

    const rejected = new Error('asynchronous failure');
    handler.mockRejectedValueOnce(rejected);
    await expect(invoke()).rejects.toBe(rejected);
    expect(rejected).toMatchObject(metadata);

    const invalidThen = new Error('then getter failure');
    handler.mockReturnValueOnce({
      // oxlint-disable-next-line unicorn/no-thenable -- a then getter may throw during assimilation
      get then() {
        throw invalidThen;
      },
    });
    expect(invoke).toThrow(invalidThen);
    expect(invalidThen).toMatchObject(metadata);
  });
});

// A `this.load` that nobody awaits can settle after its build has finished. It must not read from
// the build then, or its rejection goes unhandled: the key comes with the load, and the module info
// reads the build only when a field is read.
test('this.load does not read from a build that finished before it settled', async () => {
  const FINISHED =
    'This plugin context or build data can no longer be used because its build has finished';
  const finished = () => Object.assign(new Error(FINISHED), { code: 'Closing' });
  let buildFinished = false;
  let settleLoad!: (key: number) => void;
  const ctx = {
    ack: () => false,
    getModuleInfoKey: () => {
      if (buildFinished) throw finished();
      return null;
    },
    getModuleInfoField: () => {
      throw finished();
    },
    load: () => new Promise<number>((resolve) => (settleLoad = resolve)),
    isCacheRecording: () => false,
  };
  let loading!: Promise<{ id: string; code: string | null }>;
  const plugin = {
    name: 'test',
    load: vi.fn(function (this: { load: (options: { id: string }) => typeof loading }) {
      loading = this.load({ id: '/dep.js' });
      return null;
    }),
  };
  const onLog = vi.fn();
  const binding = bindingifyPlugin(
    plugin,
    {},
    {},
    new PluginContextData(onLog, {}, [plugin], []),
    [],
    onLog,
    'info',
    false,
    undefined,
  );
  await (binding.load as (...args: any[]) => unknown)(ctx, 0, id, undefined);

  buildFinished = true;
  settleLoad(7);
  const info = await loading;
  expect(info.id).toBe('/dep.js');
  expect(() => info.code).toThrow(FINISHED);
});
