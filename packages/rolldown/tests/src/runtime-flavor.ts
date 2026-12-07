import { importRolldownBinding } from './load-binding';

const runtime = (await importRolldownBinding()).getRuntimeCapabilities();

// Everything runs on the calling thread: `dev()` needs MultiThread, so it is
// unsupported exactly on the CurrentThread flavor.
export const isSingleThread: boolean = runtime.flavor === 'CurrentThread';

// Any WASI artifact. Watch and symlink traversal are off on every WASI artifact,
// even threaded MultiThread, so gate those on this.
export const isWasiTest: boolean = runtime.target !== 'native';
