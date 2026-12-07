import { parentPort, workerData } from 'node:worker_threads';

import { rolldown } from 'rolldown';

const bundle = await rolldown(createInputOptions(() => 'export default 42;'));
const { output } = await bundle.generate({ format: 'esm' });
await bundle.close();
parentPort.postMessage({ built: output[0].code.includes('42') });
await new Promise((resolve) => parentPort.once('message', resolve));

if (workerData.mode === 'terminate') {
  // Stay alive with a load hook pending until the parent terminates this worker.
  parentPort.on('message', () => {});
  const pending = await rolldown(
    createInputOptions(() => {
      parentPort.postMessage('pending');
      return new Promise(() => {});
    }),
  );
  await pending.generate({ format: 'esm' });
}

function createInputOptions(load) {
  return {
    input: 'virtual:entry',
    plugins: [
      {
        name: 'runtime-restart',
        resolveId(id) {
          if (id === 'virtual:entry') {
            return '\0virtual:entry';
          }
        },
        load(id) {
          if (id === '\0virtual:entry') {
            return load();
          }
        },
      },
    ],
  };
}
