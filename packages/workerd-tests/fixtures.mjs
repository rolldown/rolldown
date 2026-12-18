// The inputs and the native output that both suites compare `@rolldown/workerd` with.
import { existsSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { build as nativeBuild } from 'rolldown';

import { plainOutput, virtualFiles } from './virtual-files.js';

export const here = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.resolve(here, '../workerd/dist');
export const entry = path.join(distDir, 'workerd.mjs');
export const wasm = path.join(distDir, 'rolldown-binding.wasm32-emscripten.wasm');
for (const file of [entry, wasm]) {
  if (!existsSync(file)) {
    throw new Error(
      `Missing ${path.relative(process.cwd(), file)}; build it with ` +
        '`pnpm --filter rolldown build-workerd-pkg:release`',
    );
  }
}

export const files = {
  '/src/main.ts': [
    "import { App } from './app';",
    "import { sum, unused } from './util';",
    'interface Options { size: number }',
    'export const options: Options = { size: sum(1, 2) };',
    'export { App };',
    "export const lazy = () => import('./lazy');",
  ].join('\n'),
  '/src/app.tsx': [
    "import { useState } from 'react';",
    'export function App({ name }: { name: string }) {',
    '  const [count] = useState(0);',
    '  return <div title={name}>{count}</div>;',
    '}',
  ].join('\n'),
  '/src/util.js': [
    'export function sum(a, b) {',
    '  const total = a + b;',
    '  return total;',
    '}',
    'export function unused() {',
    "  return 'dropped';",
    '}',
  ].join('\n'),
  '/src/lazy.ts': "export default 'lazy' as string;",
  // Enough code that building it needs well over 10 MiB of Wasm memory.
  '/big.js': Array.from(
    { length: 20000 },
    (_, i) => `export function f${i}(a) { return [a, ${i}, 'x${i}'].map((v) => v + ${i}); }`,
  ).join('\n'),
};

export const buildOptions = {
  input: '/src/main.ts',
  cwd: '/',
  output: { format: 'esm', minify: true, sourcemap: true },
};

// The same build with native Rolldown, in this process.
export async function nativeOutput(options) {
  const { output } = await nativeBuild({
    ...options,
    plugins: [virtualFiles(files)],
    write: false,
  });
  return plainOutput(output);
}
