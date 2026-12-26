// Imported first by the entries of the `node` condition.
// See internal-docs/workerd-managed-instance/implementation.md.
import { readFile } from 'node:fs/promises';
import { startDefaultInstance } from './default-instance';

await startDefaultInstance(async () => {
  // Relative to `dist/node/shared`, where the build puts this module.
  const url = new URL('../../rolldown-binding.wasm32-emscripten.wasm', import.meta.url);
  return WebAssembly.compile(await readFile(url));
});
