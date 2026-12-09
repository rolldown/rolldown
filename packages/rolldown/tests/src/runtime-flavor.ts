import { importRolldownBinding } from './load-binding';

const runtime = (await importRolldownBinding()).getRuntimeCapabilities();

// Everything runs on the calling thread: `dev()` and `watch()` need MultiThread,
// so they are unsupported exactly on the CurrentThread flavor.
export const isSingleThread: boolean = runtime.flavor === 'CurrentThread';

// Any WASI artifact. Symlink traversal is off on every WASI artifact, even
// threaded MultiThread, so gate it on this.
export const isWasiTest: boolean = runtime.target !== 'native';

// The threaded WASI artifact (`wasm32-wasip1-threads`), on either flavor.
export const isThreadedWasi: boolean = runtime.target === 'wasi-threads';
