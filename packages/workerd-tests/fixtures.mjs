// The inputs and the native output that both suites compare `@rolldown/workerd` with.
import { existsSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { build as nativeBuild } from 'rolldown';

import { plainOutput, virtualFiles } from './virtual-files.js';

export const here = path.dirname(fileURLToPath(import.meta.url));
export const distDir = path.resolve(here, '../workerd/dist');
export const wasm = path.join(distDir, 'rolldown-binding.wasm32-emscripten.wasm');
for (const file of [path.join(distDir, 'index.mjs'), wasm]) {
  if (!existsSync(file)) {
    throw new Error(
      `Missing ${path.relative(process.cwd(), file)}. Build it with \`just build-rolldown\` and ` +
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

const native = await nativeBuild({
  ...buildOptions,
  tsconfig: false,
  plugins: [virtualFiles(files)],
  write: false,
});
export const nativeOutput = plainOutput(native.output);

/** The Worker `file` in one file, resolved with the conditions Wrangler uses. */
export async function bundleWorker(file) {
  const { output } = await nativeBuild({
    input: path.join(here, file),
    platform: 'browser',
    resolve: { conditionNames: ['workerd', 'worker', 'browser', 'import', 'default'] },
    external: ['./files.js', '@rolldown/workerd/rolldown.wasm'],
    tsconfig: false,
    output: { format: 'esm', codeSplitting: false },
    write: false,
  });
  return output[0].code;
}
