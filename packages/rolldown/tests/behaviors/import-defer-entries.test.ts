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

test.each([
  {
    name: 'promise gate',
    wait: 'await new Promise((resolve) => { globalThis.release = resolve; });',
  },
  {
    name: 'await 0',
    wait: 'await 0;',
  },
] as const)(
  'a leading deferred CommonJS import preserves concurrent async sibling startup, $name',
  async ({ wait }) => {
    const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-defer-leading-cjs-tla-'));
    onTestFinished(() => rm(cwd, { recursive: true, force: true }));
    await writeFile(path.join(cwd, 'a.cjs'), "console.log('a');\nexports.v = 1;\n");
    await writeFile(
      path.join(cwd, 'wait.mjs'),
      `console.log('start');\n${wait}\nconsole.log('end');\nexport const v = 1;\n`,
    );
    await writeFile(
      path.join(cwd, 'rel.cjs'),
      "console.log('rel');\nglobalThis.release?.();\nexports.v = 1;\n",
    );
    await writeFile(
      path.join(cwd, 'main.mjs'),
      [
        "import './a.cjs';",
        "import './wait.mjs';",
        "import './rel.cjs';",
        "import defer * as a from './a.cjs';",
        "import defer * as w from './wait.mjs';",
        "import defer * as r from './rel.cjs';",
        'export const get = () => [a.v, w.v, r.v];',
        "console.log('main');",
      ].join('\n'),
    );
    const warnings: string[] = [];
    const build = await rolldown({
      cwd,
      input: 'main.mjs',
      experimental: { importDefer: true },
      onLog(level, log) {
        if (level === 'warn') warnings.push(log.message);
      },
    });
    try {
      await build.write({
        dir: 'out',
        format: 'esm',
        preserveModules: true,
        entryFileNames: '[name].mjs',
        chunkFileNames: '[name]-[hash].mjs',
      });
      expect(warnings).toEqual([]);
    } finally {
      await build.close();
    }
    const output = execFileSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        "import { get } from './main.mjs'; console.log(JSON.stringify(get()));",
      ],
      {
        cwd: path.join(cwd, 'out'),
        encoding: 'utf8',
        stdio: 'pipe',
        timeout: 10_000,
      },
    )
      .trim()
      .split(/\r?\n/);
    expect(output).toEqual(['a', 'start', 'rel', 'end', 'main', '[1,1,1]']);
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

test.each([
  { format: 'esm', preserveModules: false },
  { format: 'cjs', preserveModules: false },
  { format: 'esm', preserveModules: true },
  { format: 'cjs', preserveModules: true },
] as const)(
  'independent builds sharing a runtime keep distinct CommonJS readers, %j',
  async ({ format, preserveModules }) => {
    const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-defer-shared-runtime-'));
    onTestFinished(() => rm(cwd, { recursive: true, force: true }));
    const ext = format === 'esm' ? 'mjs' : 'cjs';
    const runtimes: string[] = [];
    for (const name of ['one', 'two']) {
      const target = `./target-${name}.cjs`;
      await writeFile(
        path.join(cwd, target),
        `console.log('factory ${name}'); module.exports = '${name}';`,
      );
      await writeFile(
        path.join(cwd, `${name}.mjs`),
        preserveModules
          ? `import defer * as ns from '${target}'; export const load = () => ns;`
          : `export const load = () => import.defer('${target}');`,
      );
      const build = await rolldown({
        cwd,
        input: `./${name}.mjs`,
        experimental: { importDefer: true },
      });
      try {
        const { output } = await build.write({
          dir: 'out',
          format,
          preserveModules,
          entryFileNames: `[name].${ext}`,
          chunkFileNames: `[name]-[hash].${ext}`,
        });
        runtimes.push(
          ...output
            .filter((item) => item.fileName.includes('runtime'))
            .map((item) => item.fileName),
        );
      } finally {
        await build.close();
      }
    }
    expect(runtimes).toHaveLength(2);
    expect(runtimes[0]).toBe(runtimes[1]);
    const result = execFileSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `
      import { load as first } from './out/one.${ext}';
      import { load as second } from './out/two.${ext}';
      const a = await first(), b = await second();
      console.log(a === b, a === await first());
      console.log(a.default, b.default);
    `,
      ],
      { cwd, encoding: 'utf8', stdio: 'pipe' },
    );
    expect(result.trim().split(/\r?\n/)).toEqual([
      'false true',
      'factory one',
      'factory two',
      'one two',
    ]);
  },
);
