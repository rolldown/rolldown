// Imported first by the entries of the `workerd` condition, so the default instance is ready
// before the code that imports them runs. The Wasm import is kept external, so the app's bundler
// loads it like the app's own import of `@rolldown/workerd/rolldown.wasm`.
// See internal-docs/workerd-managed-instance/implementation.md.
import wasmModule from '@rolldown/workerd/rolldown.wasm';
import { startDefaultInstance } from './default-instance';

await startDefaultInstance(async () => wasmModule);
