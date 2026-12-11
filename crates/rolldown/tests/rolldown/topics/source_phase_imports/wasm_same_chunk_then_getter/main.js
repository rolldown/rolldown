import source wasm from './add.wasm';

let ready = false;
const events = [];
Object.defineProperty(wasm, 'then', {
  configurable: true,
  get() {
    events.push(ready ? 'ready' : 'early');
    if (!ready) throw new Error('source read before setup');
  },
});

export const result = import.source('./add.wasm');
queueMicrotask(() => {
  ready = true;
  events.push('setup-finished');
});
events.push('caller-finished');
export { events, wasm };
