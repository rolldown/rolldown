// Imported first by the entries of the `default` condition, which web pages use.
// See internal-docs/workerd-managed-instance/implementation.md.
import { startDefaultInstance } from './default-instance';

await startDefaultInstance(async () => {
  // Relative to `dist/shared`, where the build puts this module.
  const url = new URL('../rolldown-binding.wasm32-emscripten.wasm', import.meta.url);
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Failed to load ${url}: ${response.status}`);
  return response.headers.get('content-type') === 'application/wasm'
    ? WebAssembly.compileStreaming(response)
    : WebAssembly.compile(await response.arrayBuffer());
});
