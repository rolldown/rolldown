import { log } from './log.js';

// A local binding named `globalThis` is not the global object. With two reads, the DCE of the scan
// stage keeps the binding.
const globalThis = Object.create(null, { key: { get: () => log('LIVE_shadowed_getter') } });
globalThis.key;
globalThis.key;
const { key } = globalThis;
const { missing = log('LIVE_default') } = Object;
const { [log('LIVE_key')]: computed } = Object;
