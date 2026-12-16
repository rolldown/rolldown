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
