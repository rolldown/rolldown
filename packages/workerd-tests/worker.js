// The worker the suite runs in workerd. The suite serves `./config.js` (whether the instance is
// made at module scope) and `./files.js`.
import { build, createInstance, minify, transform } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/rolldown.wasm';
import config from './config.js';
import files from './files.js';
import { plainOutput, virtualFiles } from './virtual-files.js';

let instance = config.eager ? await createInstance(wasmModule) : undefined;
const plugins = [virtualFiles(files)];

async function run(op, options) {
  if (op === 'reset') {
    await instance?.dispose().catch(() => {});
    instance = await createInstance(wasmModule, options);
    return { memoryBytes: instance.memoryBytes };
  }
  instance ??= await createInstance(wasmModule);
  switch (op) {
    case 'build': {
      const { output } = await build({ instance, plugins, ...options });
      return { output: plainOutput(output) };
    }
    case 'build-then-dispose': {
      const { output } = await build({ instance, plugins, ...options });
      await instance.dispose();
      instance = undefined;
      return { output: plainOutput(output) };
    }
    case 'build-waiting': {
      // Every `load` hook waits on a timer of this request first.
      const { waitMs, ...rest } = options;
      const wait = {
        name: 'wait',
        load: () => new Promise((resolve) => setTimeout(() => resolve(null), waitMs)),
      };
      const { output } = await build({ instance, plugins: [wait, ...plugins], ...rest });
      return { output: plainOutput(output) };
    }
    case 'concurrent': {
      const results = await Promise.all(
        [0, 1, 2].map(() => build({ instance, plugins, ...options })),
      );
      return { outputs: results.map(({ output }) => plainOutput(output)) };
    }
    case 'transform':
      return await transform('/input.tsx', files['/src/app.tsx'], { instance, ...options });
    case 'minify':
      return await minify('/input.js', files['/src/util.js'], { instance, ...options });
    case 'parse': {
      let type;
      const plugin = {
        name: 'parse',
        transform(code) {
          type = this.parse(code).type;
        },
      };
      await build({ instance, input: '/src/util.js', cwd: '/', plugins: [...plugins, plugin] });
      return { type };
    }
    case 'binary-asset': {
      const plugin = {
        name: 'binary-asset',
        buildStart() {
          this.emitFile({ type: 'asset', fileName: 'a.bin', source: new Uint8Array([1, 2, 3]) });
        },
      };
      const { output } = await build({
        instance,
        input: '/src/util.js',
        cwd: '/',
        plugins: [...plugins, plugin],
      });
      return { bytes: Array.from(output.find((item) => item.fileName === 'a.bin').source) };
    }
    case 'dispose':
      await instance.dispose();
      return { disposed: instance.disposed };
    case 'dispose-stuck-build': {
      // A hook that never settles, like one waiting on I/O of a cancelled request.
      let loading;
      const reached = new Promise((resolve) => (loading = resolve));
      const stuck = build({
        instance,
        input: '/stuck.js',
        cwd: '/',
        plugins: [
          { name: 'stuck', resolveId: (id) => id, load: () => (loading(), new Promise(() => {})) },
        ],
      }).then(
        () => 'built',
        (error) => error.message,
      );
      await reached;
      await instance.dispose();
      return { stuck: await stuck, disposed: instance.disposed };
    }
    case 'dispose-in-options-hook': {
      // A build waits in its `options` hook while its instance is disposed, and
      // resumes while a build on the next instance is running.
      let resume;
      const resumed = new Promise((resolve) => (resume = resolve));
      let waiting;
      const reached = new Promise((resolve) => (waiting = resolve));
      let staleBuildStarted;
      const staleStarted = new Promise((resolve) => (staleBuildStarted = resolve));
      let staleRan = false;
      const stale = build({
        instance,
        input: '/src/util.js',
        cwd: '/',
        plugins: [
          ...plugins,
          { name: 'waits', options: () => (waiting(), resumed.then(() => {})) },
          {
            name: 'probe',
            buildStart() {
              staleRan = true;
              staleBuildStarted();
            },
          },
        ],
      }).then(
        () => 'built',
        (error) => error.message,
      );
      await reached;
      await instance.dispose();
      instance = await createInstance(wasmModule);
      const next = await build({
        instance,
        input: '/src/util.js',
        cwd: '/',
        plugins: [
          ...plugins,
          {
            name: 'holds',
            async buildStart() {
              resume();
              await Promise.race([
                staleStarted,
                new Promise((resolve) => setTimeout(resolve, 200)),
              ]);
            },
          },
        ],
      });
      return { stale: await stale, staleRan, nextBuilt: next.output.length > 0 };
    }
    default:
      throw new Error(`unknown op ${op}`);
  }
}

export default {
  async fetch(request) {
    const { op, options } = await request.json();
    try {
      return Response.json({ ok: true, result: await run(op, options) });
    } catch (error) {
      return Response.json({
        ok: false,
        error: String(error?.message ?? error),
        broken: instance?.broken ?? false,
      });
    }
  },
};
