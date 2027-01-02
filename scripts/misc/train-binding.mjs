import assert from 'node:assert/strict';
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { isAbsolute, join, resolve } from 'node:path';

import { rolldown } from '../../packages/rolldown/dist/index.mjs';

const require = createRequire(import.meta.url);
const library = process.argv[2];
assert(require.cache[library], 'Expected the package to load the instrumented binding');
const { parseSync, transformSync, minifySync } = require(library);

async function generate(input, output, cwd = process.cwd()) {
  const bundle = await rolldown({
    cwd,
    input,
    platform: 'node',
    logLevel: 'silent',
    preserveEntrySignatures: 'exports-only',
    external:
      input === 'packages/rolldown/src/index.ts'
        ? (id) => id.endsWith('.node') || (!id.startsWith('.') && !isAbsolute(id))
        : undefined,
  });

  try {
    const result = await bundle.generate(output);
    assert(result.output[0].code.length);

    return result.output.length;
  } finally {
    await bundle.close();
  }
}

const vue = 'packages/bench/vue-entry.js';
const inputs = [
  vue,
  createRequire(resolve(vue)).resolve('react-dom/client'),
  require.resolve('typescript'),
  'packages/rolldown/src/index.ts',
];

for (const input of inputs) {
  await generate(input, {});
  await generate(input, { minify: true, sourcemap: true });
}

const sources = [];

const directories = [
  'packages/rolldown/src',
  'packages/debug/src',
  'docs/.vitepress',
  'docs/data-loading',
];

for (const dir of directories) {
  const files = readdirSync(dir, { recursive: true }).sort((a, b) => a.localeCompare(b));

  for (const file of files) {
    if (!/\.[jt]sx?$/.test(file) || file.endsWith('.d.ts')) continue;

    const name = join(dir, file);
    sources.push([name, readFileSync(name, 'utf8')]);
  }
}

for (let round = 0; round < 12; round++) {
  for (const [name, code] of sources) {
    // Reading the lazy getters includes AST serialization in the profile
    const { program, module, comments, errors } = parseSync(name, code, {});
    assert(errors.length || (program && module && comments));

    if (round > 1 || errors.length) continue;

    const options = round === 0 ? {} : { target: 'es2015', sourcemap: true };
    const transformed = transformSync(name, code, options);

    if (transformed.code) minifySync('entry.js', transformed.code);
  }
}

// Exercise shared chunks reached through overlapping dynamic imports
const cwd = mkdtempSync(join(tmpdir(), 'rolldown-training-'));

try {
  const pages = Array.from({ length: 96 }, (_, i) => i);
  const entries = ['editor', 'public', 'archive'];

  for (let i = 0; i < 24; i++) {
    writeFileSync(
      join(cwd, `group-${i}.ts`),
      `export const group = new Map<number, string>([[0, "group ${i}"]]);`,
    );
  }

  for (const i of pages) {
    writeFileSync(
      join(cwd, `page-${i}.ts`),
      `
      import { group } from './group-${i % 24}';
      import { group as next } from './group-${(i + 1) % 24}';
      export function label(day: number) { return group.get(day) ?? next.get(day); }
    `,
    );
  }

  for (const [index, entry] of entries.entries()) {
    const imports = pages
      .filter((i) => i % entries.length !== index)
      .map((i) => `() => import('./page-${i}')`);
    writeFileSync(join(cwd, `${entry}.ts`), `export const pages = [${imports.join(',')}];`);
  }

  const input = entries.map((entry) => `./${entry}.ts`);
  const options = { strictExecutionOrder: true };
  const full = await generate(input, options, cwd);
  const inline = await generate(
    input,
    { ...options, codeSplitting: { inlineChunks: { maxSize: 8192 } } },
    cwd,
  );
  assert(inline < full, 'Expected chunk inlining to reduce the file count');

  writeFileSync(join(cwd, 'incomplete.ts'), 'export { theme } from "./theme";');

  for (let i = 0; i < 12; i++) {
    await assert.rejects(generate('./incomplete.ts', {}, cwd), /theme/);
  }
} finally {
  rmSync(cwd, { recursive: true, force: true });
}
