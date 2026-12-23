// The worker the suite runs in workerd, bundled like Wrangler does. The suite serves `./files.js`.
// Imported first: `TsconfigCache` must load even before the default instance is ready.
import { minify, transform, TsconfigCache } from '@rolldown/workerd/utils';
import {
  build,
  createInstance,
  getDefaultInstance,
  rolldown,
  RolldownMagicString,
  watch,
  withInstance,
} from '@rolldown/workerd';
import { memfs } from '@rolldown/workerd/experimental';
import { parseAst } from '@rolldown/workerd/parseAst';
import wasmModule from '@rolldown/workerd/rolldown.wasm';
import files from './files.js';
import { plainOutput, virtualFiles } from './virtual-files.js';

// The instance of the calls that use `withInstance()`; the others use the default instance.
let instance;
const plugins = [virtualFiles(files)];

async function buildOutput(options) {
  const { output } = await build({ plugins, ...options, write: false });
  return plainOutput(output);
}

function message(promise) {
  return promise.then(
    () => 'built',
    (error) => error.message,
  );
}

// A build whose `load` hook never settles, like one waiting on I/O of a cancelled request.
function stuckBuild(reached) {
  return build({
    input: '/stuck.js',
    cwd: '/',
    write: false,
    plugins: [
      { name: 'stuck', resolveId: (id) => id, load: () => (reached(), new Promise(() => {})) },
    ],
  });
}

async function run(op, options) {
  switch (op) {
    case 'reset':
      await instance?.dispose().catch(() => {});
      instance = await createInstance(wasmModule, options);
      return;
    case 'dispose':
      await instance.dispose();
      return;
    case 'rolldown': {
      const { output: outputOptions, ...inputOptions } = options;
      const bundle = await rolldown({ plugins, ...inputOptions });
      try {
        return { output: plainOutput((await bundle.generate(outputOptions)).output) };
      } finally {
        await bundle.close();
      }
    }
    case 'build':
      return { output: await buildOutput(options) };
    case 'build-on-instance':
      instance ??= await createInstance(wasmModule);
      return withInstance(instance, async () => ({ output: await buildOutput(options) }));
    case 'build-waiting': {
      const { waitMs, ...rest } = options;
      const wait = {
        name: 'wait',
        load: () => new Promise((resolve) => setTimeout(() => resolve(null), waitMs)),
      };
      return { output: await buildOutput({ ...rest, plugins: [wait, ...plugins] }) };
    }
    case 'utils':
      return {
        transformed: (await transform('/input.tsx', files['/src/app.tsx'], options.transform)).code,
        minified: (await minify('/input.js', files['/src/util.js'], options.minify)).code,
        astType: parseAst(files['/src/util.js']).type,
        isTsconfigCache: new TsconfigCache() instanceof TsconfigCache,
      };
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
      await buildOutput({ input: '/src/util.js', cwd: '/', plugins: [...plugins, plugin] });
      return seen;
    }
    case 'unsupported':
      return {
        watch: await message(Promise.resolve().then(() => watch(options))),
        write: await message(build({ plugins, ...options })),
        magicString: await message(Promise.resolve().then(() => new RolldownMagicString('a'))),
        memfs: typeof memfs,
      };
    case 'binary-asset': {
      const plugin = {
        name: 'binary-asset',
        buildStart() {
          this.emitFile({ type: 'asset', fileName: 'a.bin', source: new Uint8Array([1, 2, 3]) });
        },
      };
      const { output } = await build({
        input: '/src/util.js',
        cwd: '/',
        plugins: [...plugins, plugin],
        write: false,
      });
      return { bytes: Array.from(output.find((item) => item.fileName === 'a.bin').source) };
    }
    case 'replace-default': {
      const first = await getDefaultInstance();
      let reached;
      const reaching = new Promise((resolve) => (reached = resolve));
      const stuck = message(stuckBuild(reached));
      await reaching;
      const disposing = first.dispose();
      let during;
      try {
        parseAst('0');
      } catch (error) {
        during = error.message;
      }
      await disposing;
      const next = await getDefaultInstance();
      return {
        stuck: await stuck,
        during,
        firstDisposed: first.disposed,
        replaced: next !== first && !next.disposed,
        output: await buildOutput(options),
      };
    }
    case 'dispose-stuck-build': {
      instance ??= await createInstance(wasmModule);
      let reached;
      const reaching = new Promise((resolve) => (reached = resolve));
      const stuck = message(withInstance(instance, () => stuckBuild(reached)));
      await reaching;
      await instance.dispose();
      return { stuck: await stuck, disposed: instance.disposed };
    }
    case 'dispose-mid-build': {
      instance ??= await createInstance(wasmModule);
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
      const failed = await message(
        withInstance(instance, () =>
          buildOutput({ input: '/entry.js', cwd: '/', plugins: [counter, virtualFiles(modules)] }),
        ),
      );
      await disposing;
      await new Promise((resolve) => setTimeout(resolve, 100));
      return { failed, loadsAtDispose, loadsAfter: loads };
    }
    case 'two-instances': {
      instance ??= await createInstance(wasmModule);
      // A call on another instance rejects while a build here waits in a hook.
      let release;
      const released = new Promise((resolve) => (release = resolve));
      let reached;
      const waiting = new Promise((resolve) => (reached = resolve));
      const held = withInstance(instance, () =>
        buildOutput({
          input: '/src/util.js',
          cwd: '/',
          plugins: [...plugins, { name: 'holds', buildStart: () => (reached(), released) }],
        }),
      );
      await waiting;
      const other = await createInstance(wasmModule);
      try {
        const blocked = await message(withInstance(other, () => buildOutput(options)));
        release();
        await held;
        return { blocked, output: await withInstance(other, () => buildOutput(options)) };
      } finally {
        await other.dispose();
      }
    }
    case 'end-while-other-active': {
      instance ??= await createInstance(wasmModule);
      let release;
      const released = new Promise((resolve) => (release = resolve));
      let reached;
      const waiting = new Promise((resolve) => (reached = resolve));
      const holds = { name: 'holds', buildStart: () => (reached(), released) };
      const onDefault = buildOutput({ ...options, plugins: [holds, ...plugins] });
      await waiting;
      return withInstance(instance, async () => {
        release();
        return { output: await onDefault };
      });
    }
    case 'outlive-instance': {
      // A build on the default instance waits in a `load` hook, with its tasks on the async
      // runtime, while builds on another instance outlive that instance and close. Two, as the
      // waiting build holds the runtime twice: for its bundler and for its pending call.
      let release;
      const released = new Promise((resolve) => (release = resolve));
      let reachedDefault;
      const defaultWaiting = new Promise((resolve) => (reachedDefault = resolve));
      const holds = { name: 'holds', load: () => (reachedDefault(), released.then(() => null)) };
      const onDefault = buildOutput({ ...options, plugins: [holds, ...plugins] });
      await defaultWaiting;
      const other = await createInstance(wasmModule);
      const reaching = [];
      const stale = [0, 1].map(() => {
        let reached;
        reaching.push(new Promise((resolve) => (reached = resolve)));
        return message(withInstance(other, () => stuckBuild(reached)));
      });
      await Promise.all(reaching);
      await other.dispose();
      release();
      return { stale: await Promise.all(stale), output: await onDefault };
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
