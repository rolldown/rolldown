// Builds with `@rolldown/workerd` in a web page or a Web Worker. web.mjs serves it.
import { build, createInstance, withInstance } from './dist/index.mjs';
// These entries must load without an instance too.
import './dist/experimental-index.mjs';
import './dist/utils-index.mjs';
import { plainOutput, virtualFiles } from './virtual-files.js';

export async function run(files, options) {
  const instance = await createInstance(
    await WebAssembly.compileStreaming(fetch('./dist/rolldown-binding.wasm32-emscripten.wasm')),
  );
  try {
    const output = await withInstance(instance, async () => {
      const { output } = await build({ plugins: [virtualFiles(files)], ...options, write: false });
      return plainOutput(output);
    });
    return { crossOriginIsolated, output };
  } finally {
    await instance.dispose();
  }
}

if (typeof WorkerGlobalScope !== 'undefined') {
  self.onmessage = ({ data }) => {
    run(data.files, data.options).then(postMessage, (error) => postMessage({ error: error.stack }));
  };
}
