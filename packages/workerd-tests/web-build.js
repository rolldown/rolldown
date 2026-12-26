// Builds with `@rolldown/workerd` in a web page or a Web Worker. web.mjs serves it.
import { build, createInstance, withInstance } from './dist/index.mjs';
import { parseAst } from './dist/parse-ast-index.mjs';
import { plainOutput, virtualFiles } from './virtual-files.js';

// The default instance must be ready at module scope.
const { type } = parseAst('0');

export async function run(files, options) {
  const buildOutput = async () => {
    const { output } = await build({ plugins: [virtualFiles(files)], ...options, write: false });
    return plainOutput(output);
  };
  const instance = await createInstance(
    await WebAssembly.compileStreaming(fetch('./dist/rolldown-binding.wasm32-emscripten.wasm')),
  );
  try {
    return {
      crossOriginIsolated,
      type,
      output: await buildOutput(),
      instanceOutput: await withInstance(instance, buildOutput),
    };
  } finally {
    await instance.dispose();
  }
}

if (typeof WorkerGlobalScope !== 'undefined') {
  self.onmessage = ({ data }) => {
    run(data.files, data.options).then(postMessage, (error) => postMessage({ error: error.stack }));
  };
  // A message sent before the imports have finished is lost.
  postMessage('ready');
}
