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
    return;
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
      const { waitMs, ...rest } = options;
      const wait = {
        name: 'wait',
        load: () => new Promise((resolve) => setTimeout(() => resolve(null), waitMs)),
      };
      const { output } = await build({ instance, plugins: [wait, ...plugins], ...rest });
      return { output: plainOutput(output) };
    }
    case 'transform':
      return await transform('/input.tsx', files['/src/app.tsx'], { instance, ...options });
    case 'minify':
      return await minify('/input.js', files['/src/util.js'], { instance, ...options });
    case 'plugin-helpers': {
      const seen = {};
      const plugin = {
        name: 'helpers',
        transform(code, _id, meta) {
          seen.type = this.parse(code).type;
          seen.transformMagicString = typeof meta.magicString;
        },
        renderChunk(_code, _chunk, _options, meta) {
          seen.renderChunkMagicString = typeof meta.magicString;
        },
      };
      await build({ instance, input: '/src/util.js', cwd: '/', plugins: [...plugins, plugin] });
      return seen;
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
      return;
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
    case 'dispose-mid-build': {
      // dispose() from its own turn while the build still has modules to load.
      const modules = {};
      for (let i = 0; i < 400; i++) modules[`/m${i}.js`] = `export const v${i} = ${i};`;
      modules['/entry.js'] = Object.keys(modules)
        .map((id) => `import '${id}';`)
        .join('\n');
      let loads = 0;
      let loadsAtDispose;
      let startDispose;
      const disposing = new Promise((resolve) => (startDispose = resolve));
      const counter = {
        name: 'counter',
        load() {
          if (++loads === 200) {
            const channel = new MessageChannel();
            channel.port1.onmessage = () => {
              channel.port1.close();
              loadsAtDispose = loads;
              startDispose(instance.dispose());
            };
            channel.port2.postMessage(null);
          }
          return null;
        },
      };
      const failed = await build({
        instance,
        input: '/entry.js',
        cwd: '/',
        plugins: [counter, virtualFiles(modules)],
      }).then(
        () => 'built',
        (error) => error.message,
      );
      await disposing;
      await new Promise((resolve) => setTimeout(resolve, 100));
      return { failed, loadsAtDispose, loadsAfter: loads };
    }
    case 'two-instances': {
      // A build on another instance rejects while a build here waits in a hook.
      let release;
      const released = new Promise((resolve) => (release = resolve));
      let reached;
      const waiting = new Promise((resolve) => (reached = resolve));
      const held = build({
        instance,
        input: '/src/util.js',
        cwd: '/',
        plugins: [...plugins, { name: 'holds', buildStart: () => (reached(), released) }],
      });
      await waiting;
      const other = await createInstance(wasmModule);
      try {
        const blocked = await build({ instance: other, plugins, ...options }).then(
          () => 'built',
          (error) => error.message,
        );
        release();
        await held;
        const { output } = await build({ instance: other, plugins, ...options });
        return { blocked, output: plainOutput(output) };
      } finally {
        await other.dispose();
      }
    }
    case 'outlive-instance': {
      // Builds of a disposed instance resume while a build on the next instance is running: one
      // waited in its `options` hook, two in `generate()`.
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
      let lateWaiting = 0;
      let lateReached;
      const lateBothReached = new Promise((resolve) => (lateReached = resolve));
      const waitsInGenerate = {
        name: 'waits-in-generate',
        outputOptions(outputOptions) {
          if (++lateWaiting === 2) lateReached();
          return { ...outputOptions, plugins: [resumed.then(() => null)] };
        },
      };
      const late = [0, 1].map(() =>
        build({
          instance,
          input: '/src/util.js',
          cwd: '/',
          plugins: [...plugins, waitsInGenerate],
        }).then(
          () => 'built',
          (error) => error.message,
        ),
      );
      await Promise.all([reached, lateBothReached]);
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
      return {
        stale: await stale,
        late: await Promise.all(late),
        staleRan,
        nextBuilt: next.output.length > 0,
      };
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
