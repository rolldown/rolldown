// Builds with `@rolldown/workerd` in a web page or a Web Worker. web.mjs serves it.
import { build, createInstance } from './workerd.mjs';
import { plainOutput, virtualFiles } from './virtual-files.js';

export async function run(files, options) {
  const instance = await createInstance(
    await WebAssembly.compileStreaming(fetch('./rolldown.wasm')),
  );
  try {
    const { output } = await build({ instance, plugins: [virtualFiles(files)], ...options });
    return { crossOriginIsolated, output: plainOutput(output) };
  } finally {
    await instance.dispose();
  }
}

if (typeof WorkerGlobalScope !== 'undefined') {
  self.onmessage = ({ data }) => {
    run(data.files, data.options).then(postMessage, (error) => postMessage({ error: error.stack }));
  };
}
