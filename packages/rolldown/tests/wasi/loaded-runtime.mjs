import { createRequire } from 'node:module';

/**
 * The runtime report of the binding rolldown loaded, read from the require cache.
 * `getRuntimeSupport()` cannot tell the artifacts apart: threadless WASI and
 * threaded WASI on CurrentThread report the same workflow support.
 */
export function loadedRuntime() {
  const require = createRequire(import.meta.url);
  const binding = Object.values(require.cache).find(
    (entry) => typeof entry?.exports?.getRuntimeCapabilities === 'function',
  );
  if (!binding) throw new Error('rolldown has not loaded its binding yet');
  const { target, flavor } = binding.exports.getRuntimeCapabilities();
  return { target, flavor };
}
