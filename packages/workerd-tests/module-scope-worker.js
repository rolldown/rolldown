// The pattern the README and the guide show: one instance created at module
// scope, where workerd allows no timers, random values or I/O, and shared by
// every request. `suite.mjs` sends two requests at once.
import { build, createInstance } from './workerd.browser.mjs';
import wasmModule from './rolldown-binding.wasm32-wasip1.wasm';

const instance = await createInstance(wasmModule);

// Each build waits in `load` until the other request has started too, so the
// two builds overlap on the shared instance.
let started = 0;
let bothStarted;
const bothStartedPromise = new Promise((resolve) => {
  bothStarted = resolve;
});

function waitForBothRequests() {
  let timer;
  return Promise.race([
    bothStartedPromise.then(() => true),
    new Promise((resolve) => {
      timer = setTimeout(() => resolve(false), 5_000);
    }),
  ]).finally(() => clearTimeout(timer));
}

export default {
  async fetch(request) {
    const value = Number(new URL(request.url).searchParams.get('value'));
    started += 1;
    if (started === 2) bothStarted();
    const { output } = await build({
      instance,
      input: 'virtual:entry',
      plugins: [
        {
          name: 'virtual',
          resolveId: (source) => (source.startsWith('virtual:') ? source : null),
          async load(id) {
            if (id === 'virtual:entry') {
              return "export { value, overlapped } from 'virtual:value';\n";
            }
            if (id !== 'virtual:value') return null;
            const overlapped = await waitForBothRequests();
            return `export const value = ${value};\nexport const overlapped = ${overlapped};\n`;
          },
        },
      ],
      output: { format: 'esm' },
    });
    return new Response(output[0].code);
  },
};
