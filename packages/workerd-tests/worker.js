// The worker the suite runs in workerd. `suite.mjs` replaces `__EAGER__` with
// whether the instance is made at module scope, and serves `./files.js`.
import { build, createInstance, minify, transform } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/rolldown.wasm';
import files from './files.js';

const EAGER = __EAGER__;
let instance = EAGER ? await createInstance(wasmModule) : undefined;

const virtualFiles = {
  name: 'virtual-files',
  resolveId(source, importer) {
    if (source in files) return source;
    if (importer && source.startsWith('.')) {
      const id = new URL(source, `file://${importer}`).pathname;
      for (const candidate of [id, `${id}.ts`, `${id}.tsx`, `${id}.js`]) {
        if (candidate in files) return candidate;
      }
    }
    return { id: source, external: true };
  },
  async load(id) {
    // An async hook: a JS turn between Rust calls.
    await Promise.resolve();
    return files[id] ?? null;
  },
};

function plainOutput(output) {
  return output.map((item) =>
    item.type === 'chunk'
      ? { fileName: item.fileName, code: item.code, map: item.map && JSON.stringify(item.map) }
      : { fileName: item.fileName, source: String(item.source) },
  );
}

async function run(op, options) {
  if (op === 'reset') {
    await instance?.dispose().catch(() => {});
    instance = await createInstance(wasmModule, options);
    return { memoryBytes: instance.memoryBytes };
  }
  instance ??= await createInstance(wasmModule);
  switch (op) {
    case 'build': {
      const { output } = await build({ instance, plugins: [virtualFiles], ...options });
      return { output: plainOutput(output) };
    }
    case 'concurrent': {
      const results = await Promise.all(
        [0, 1, 2].map(() => build({ instance, plugins: [virtualFiles], ...options })),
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
