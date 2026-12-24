#!/usr/bin/env node
// rustc's linker for `wasm32-unknown-emscripten`, set by `build-binding.ts`. It links as rustc asks,
// for web pages and workers. Then it links the binding again for Node.js, where the JavaScript glue
// uses the real file system. `@rolldown/workerd` ships one `.wasm` for both.
// See internal-docs/workerd-managed-instance/implementation.md.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, rmSync } from 'node:fs';
import path from 'node:path';

const args = process.argv.slice(2);
const emcc = (args) => execFileSync('emcc', args, { stdio: 'inherit' });

emcc(args);

const webGlue = args[args.lastIndexOf('-o') + 1];
// Dependencies such as `oxc_sourcemap` are linked too.
if (path.basename(webGlue) === 'rolldown_binding.mjs') {
  const nodeGlue = path.join(import.meta.dirname, 'src/emscripten-node/rolldown_binding.mjs');
  mkdirSync(path.dirname(nodeGlue), { recursive: true });
  emcc([...args, '-sENVIRONMENT=node', '-sNODERAWFS=1', '-o', nodeGlue]);

  const [webWasm, nodeWasm] = [webGlue, nodeGlue].map((glue) => glue.replace(/\.mjs$/, '.wasm'));
  if (!readFileSync(webWasm).equals(readFileSync(nodeWasm))) {
    throw new Error(`${webWasm} and ${nodeWasm} must be equal`);
  }
  rmSync(nodeWasm);
}
