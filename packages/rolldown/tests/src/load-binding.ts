import { readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type * as Binding from '../../src/binding.cjs';

export function loadBinding(): typeof Binding {
  return createRequire(import.meta.url)(getBindingPath());
}

/**
 * The binding instance that `rolldown` uses. The native glue loads the `.node` file with
 * `require`, so `loadBinding()` gets that instance. The WASI glue imports its `.cjs` file and
 * vitest runs that import itself, so `require` would load a second instance there.
 */
export async function importRolldownBinding(): Promise<typeof Binding> {
  return process.env.ROLLDOWN_WASI_TEST
    ? await import(pathToFileURL(getBindingPath()).href)
    : loadBinding();
}

export function getBindingPath(): string {
  if (process.env.ROLLDOWN_WASI_TEST) {
    // The threadless lane ships `rolldown-binding.wasip1.cjs`; the threaded lane
    // ships `rolldown-binding.wasi.cjs`. Load whichever flavor dist holds.
    const wasiFile = readdirSync(new URL('../../dist/', import.meta.url)).find(
      (file) => file === 'rolldown-binding.wasip1.cjs' || file === 'rolldown-binding.wasi.cjs',
    );
    if (!wasiFile) {
      throw new Error('No WASI binding found in dist. Run `just build-rolldown-wasi` first.');
    }
    return fileURLToPath(new URL(`../../dist/${wasiFile}`, import.meta.url));
  }

  const bindingFile = readdirSync(new URL('../../dist/', import.meta.url)).find((file) =>
    file.endsWith('.node'),
  );
  if (!bindingFile) {
    throw new Error('No native binding found in dist. Run `just build-rolldown` first.');
  }
  return fileURLToPath(new URL(`../../dist/${bindingFile}`, import.meta.url));
}
