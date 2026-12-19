import { execFileSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { rolldown, type OutputOptions } from 'rolldown';
import { expect, onTestFinished, test } from 'vitest';

async function buildEntries(
  main: string,
  target: string,
  output: OutputOptions,
  emitted: boolean,
  targetName = 'target.mjs',
) {
  const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-defer-entries-'));
  onTestFinished(() => rm(cwd, { recursive: true, force: true }));
  await writeFile(path.join(cwd, 'main.mjs'), main);
  await writeFile(path.join(cwd, targetName), target);
  const ext = output.format === 'cjs' ? 'cjs' : 'mjs';
  const fileName = emitted ? `public.${ext}` : `target.${ext}`;
  const warnings: string[] = [];
  const build = await rolldown({
    cwd,
    input: emitted ? ['main.mjs'] : ['main.mjs', targetName],
    experimental: { importDefer: true },
    onLog(level, log) {
      if (level === 'warn') warnings.push(log.message);
    },
    plugins: emitted
      ? [
          {
            name: 'public-entry',
            buildStart() {
              this.emitFile({ type: 'chunk', id: `./${targetName}`, fileName });
            },
          },
        ]
      : [],
  });
  try {
    const result = await build.write({
      dir: 'out',
      entryFileNames: `[name].${ext}`,
      chunkFileNames: `[name]-[hash].${ext}`,
      ...output,
    });
    expect(warnings).toEqual([]);
    const entry = result.output.find((item) => item.fileName === fileName);
    expect(entry).toMatchObject({ facadeModuleId: expect.stringContaining(targetName) });
  } finally {
    await build.close();
  }

  const load = (file: string) => (ext === 'cjs' ? `require('./${file}')` : `import('./${file}')`);
  const prelude = `import { createRequire } from 'node:module';
    const require = createRequire(import.meta.url);
    const main = () => ${load(`main.${ext}`)};
    const direct = () => ${load(fileName)};`;
  return (script: string) =>
    execFileSync(process.execPath, ['--input-type=module', '-e', prelude + script], {
      cwd: path.join(cwd, 'out'),
      encoding: 'utf8',
      stdio: 'pipe',
      timeout: 10_000,
    })
      .trim()
      .split(/\r?\n/);
}

test.each([
  { format: 'esm', dynamic: false, emitted: false, strict: false },
  { format: 'esm', dynamic: true, emitted: true, strict: true },
  { format: 'cjs', dynamic: false, emitted: true, strict: true },
  { format: 'cjs', dynamic: true, emitted: false, strict: false },
] as const)(
  'preserved public entry shares live bindings with deferred reads, %j',
  async ({ format, dynamic, emitted, strict }) => {
    const run = await buildEntries(
      dynamic
        ? "export const get = () => import.defer('./target.mjs');"
        : "import defer * as ns from './target.mjs'; export const get = () => ns;",
      "console.log('evaluate'); export let value = 1; export function inc() { value++; }",
      { format, preserveModules: true, strictExecutionOrder: strict },
      emitted,
    );
    expect(
      run(`
      const ns = await (await main()).get();
      console.log('deferred');
      console.log(ns.value);
      const entry = await direct();
      entry.inc();
      console.log(entry.value, ns.value, entry.inc === ns.inc);
    `),
    ).toEqual(['deferred', 'evaluate', '1', '2 2 true']);
    expect(
      run(`
      const entry = await direct();
      console.log('direct');
      const ns = await (await main()).get();
      ns.inc();
      console.log(entry.value, ns.value);
    `),
    ).toEqual(['evaluate', 'direct', '2 2']);
  },
);

test('an unused deferred binding does not load the public entry', async () => {
  const run = await buildEntries(
    "import defer * as ns from './target.mjs'; console.log('main');",
    "console.log('evaluate');",
    { preserveModules: true },
    false,
  );
  expect(run('await main(); console.log("direct"); await direct();')).toEqual([
    'main',
    'direct',
    'evaluate',
  ]);
});

test.each([
  { format: 'esm', preserveModules: true, strictExecutionOrder: false },
  { format: 'esm', preserveModules: true, strictExecutionOrder: true },
  { format: 'cjs', preserveModules: true, strictExecutionOrder: true },
  { format: 'cjs', preserveModules: false, strictExecutionOrder: false },
] satisfies OutputOptions[])(
  'a deferred CommonJS entry shares its factory with direct loads, %j',
  async (output) => {
    const run = await buildEntries(
      "import defer * as ns from './target.cjs'; export const get = () => ns;",
      "console.log('factory'); module.exports = { value: 42 };",
      output,
      false,
      'target.cjs',
    );
    const direct = output.format === 'esm' ? '(await direct()).default' : 'direct()';
    expect(
      run(`
    const ns = (await main()).get();
    console.log('deferred');
    console.log(ns.default.value);
    console.log(ns.default === ${direct});
  `),
    ).toEqual(['deferred', 'factory', '42', 'true']);
    expect(
      run(`
    const entry = ${direct};
    console.log('direct');
    console.log(entry === (await main()).get().default);
  `),
    ).toEqual(['factory', 'direct', 'true']);
  },
);

test.each(['esm', 'cjs'] as const)(
  'a public CommonJS entry can also be loaded with import.defer(), %s',
  async (format) => {
    const run = await buildEntries(
      "export const get = () => import.defer('./target.cjs');",
      "console.log('factory'); module.exports = { value: 42 };",
      { format },
      false,
      'target.cjs',
    );
    const direct = format === 'esm' ? '(await direct()).default' : 'direct()';
    expect(
      run(`
    const ns = await (await main()).get();
    console.log('deferred');
    const entry = ${direct};
    console.log('direct', entry.value, entry === ns.default);
  `),
    ).toEqual(['deferred', 'factory', 'direct 42 true']);
  },
);
