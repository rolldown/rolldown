import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { type Plugin } from './src/index';

interface CopyAddonPluginOptions {
  isCI: boolean;
  isReleasingPkgInCI: boolean;
  desireWasmFiles: boolean;
  wasmSingleThread?: boolean;
}

// Per-flavor WASI artifact sets: threaded in `src` with the `wasm32-wasi`/`wasi`
// stems, single-thread in `src/wasip1` with the `wasm32-wasip1`/`wasip1` stems and
// no worker scripts.
const WASM_FILE_LIST_THREADED = [
  'rolldown-binding.wasm32-wasi.wasm',
  'rolldown-binding.wasi-browser.js',
  'rolldown-binding.wasi.cjs',
  'wasi-worker-browser.mjs',
  'wasi-worker.mjs',
];

const WASM_FILE_LIST_SINGLE = [
  'rolldown-binding.wasm32-wasip1.wasm',
  'rolldown-binding.wasip1-browser.js',
  'rolldown-binding.wasip1.cjs',
];

export const CopyAddonPlugin = ({
  isCI,
  isReleasingPkgInCI,
  desireWasmFiles,
  wasmSingleThread,
}: CopyAddonPluginOptions): Plugin => {
  const addonsToEmit = new Map<string, string>();
  let outputDir = '';
  if (desireWasmFiles) {
    const flavorDir = wasmSingleThread ? 'src/wasip1' : 'src';
    const srcDir = join(fileURLToPath(import.meta.url), '..', flavorDir);
    const wasmFileList = wasmSingleThread ? WASM_FILE_LIST_SINGLE : WASM_FILE_LIST_THREADED;
    for (const file of wasmFileList) {
      addonsToEmit.set(join(srcDir, file), '');
    }
  }
  return {
    name: 'copy-addon',
    outputOptions(options) {
      outputDir = options.dir ?? '';
    },
    resolveId: {
      filter: {
        id: /binding/,
      },
      async handler(id, importer) {
        if (id.endsWith('.node')) {
          if (desireWasmFiles) {
            return {
              id,
              external: true,
            };
          }
          if (importer) {
            const addonPath = join(dirname(importer), id);
            if (
              await this.fs
                .stat(addonPath)
                .then((s) => s.isFile())
                .catch(() => false)
            ) {
              addonsToEmit.set(addonPath, importer);
              return {
                id: addonPath,
                external: true,
              };
            }
          }
        }
      },
    },
    async buildEnd() {
      if (!isCI && addonsToEmit.size === 0) {
        throw new Error('No .node files found');
      }
      if (isReleasingPkgInCI) {
        return;
      }
      for (const addonPath of addonsToEmit.keys()) {
        await this.fs.copyFile(addonPath, join(outputDir, basename(addonPath)));
      }
    },
  };
};
