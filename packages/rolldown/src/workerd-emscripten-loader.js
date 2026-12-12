// The deferred Emscripten loader that `build-binding --target wasm32-unknown-emscripten` generates.
// It is not committed, so TypeScript reads `workerd-emscripten-loader.d.ts` instead.
export { createInstance } from './emscripten-web/rolldown-binding.emscripten-deferred.js';
