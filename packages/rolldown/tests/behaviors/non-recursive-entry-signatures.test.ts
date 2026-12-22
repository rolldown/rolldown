import { execFileSync } from 'node:child_process';
import { access, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { type InputOptions, type OutputOptions, rolldown } from 'rolldown';
import { expect, test } from 'vitest';

async function writeFixture(cwd: string, files: Record<string, string>) {
  await mkdir(cwd, { recursive: true });
  await writeFile(path.join(cwd, 'package.json'), '{"type":"module"}');
  await Promise.all(
    Object.entries(files).map(([name, code]) => writeFile(path.join(cwd, name), code)),
  );
}

async function writeBundle(dir: string, input: InputOptions, options: OutputOptions) {
  const bundle = await rolldown(input);
  try {
    const { output } = await bundle.write({ ...options, dir });
    await writeFile(
      path.join(dir, 'package.json'),
      JSON.stringify({ type: options.format === 'cjs' ? 'commonjs' : 'module' }),
    );
    return output.map(({ fileName }) => fileName);
  } finally {
    await bundle.close();
  }
}

function runNode(cwd: string, code: string) {
  return execFileSync(process.execPath, ['--input-type=module', '-e', code], {
    cwd,
    encoding: 'utf8',
    timeout: 10_000,
  });
}

const aliasFiles = {
  'entry.js': `
    import { readA } from './a.js';
    globalThis.__readA = readA;
    export { bVal as default } from './b.js';
  `,
  'a.js': `
    import { bVal } from './b.js';
    export function readA() { return 'A:' + bVal; }
  `,
  'b.js': `
    export let bVal = 'B';
    export function setB(value) { bVal = value; }
  `,
};
const cjsFiles = {
  'top.cjs': "module.exports = require('./middle.cjs');",
  'middle.cjs': "module.exports = globalThis.skip ? 0 : require('./base.cjs');",
  'base.cjs':
    "if (globalThis.skip) throw new Error('base evaluated while skipped'); module.exports = 9;",
};

const fileNames = { entryFileNames: '[name].js', chunkFileNames: '[name].js' };
const printAliasedValue = `
  console.log(JSON.stringify([Object.keys(entry), entry.default, globalThis.__readA()]));
`;
const requireSetup = `
  import { createRequire } from 'node:module';
  const require = createRequire(import.meta.url);
`;
for (const onDemandWrapping of [false, true]) {
  const order = onDemandWrapping ? 'on-demand' : 'wrap-all';

  test.each(['esm', 'cjs-auto', 'cjs-default'] as const)(
    `keeps an aliased default export with ${order} and %s output`,
    async (mode) => {
      const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-alias-signature-'));
      try {
        await writeFixture(cwd, aliasFiles);
        const input: InputOptions = {
          cwd,
          input: { entry: 'entry.js' },
          experimental: { onDemandWrapping },
        };
        const options: OutputOptions = {
          ...fileNames,
          format: mode === 'esm' ? 'es' : 'cjs',
          exports: mode === 'cjs-default' ? 'default' : 'auto',
          minifyInternalExports: false,
          strictExecutionOrder: true,
          codeSplitting: {
            groups: [
              {
                name: 'alias-group',
                test: /(?:a|b|entry)\.js$/,
                includeDependenciesRecursively: false,
              },
            ],
          },
        };
        const strictDir = path.join(cwd, 'strict');
        const strict = await writeBundle(
          strictDir,
          { ...input, preserveEntrySignatures: 'strict' },
          options,
        );
        const allow = await writeBundle(
          path.join(cwd, 'allow'),
          { ...input, preserveEntrySignatures: 'allow-extension' },
          options,
        );
        expect(strict).toContain('alias-group.js');
        expect(allow).not.toContain('alias-group.js');

        const importSource = "const entry = await import('./entry.js');";
        const importOutput =
          mode === 'esm'
            ? importSource
            : `${requireSetup} const entry = { default: require('./entry.js') };`;
        expect(runNode(strictDir, importOutput + printAliasedValue)).toBe(
          runNode(cwd, importSource + printAliasedValue),
        );
      } finally {
        await rm(cwd, { recursive: true, force: true });
      }
    },
  );

  test(`writes the named CommonJS entry file with ${order}`, async () => {
    const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-cjs-signature-'));
    try {
      await writeFixture(cwd, cjsFiles);
      const dir = path.join(cwd, 'dist');
      const files = await writeBundle(
        dir,
        {
          cwd,
          input: [],
          preserveEntrySignatures: 'strict',
          experimental: { onDemandWrapping },
          plugins: [
            {
              name: 'emit-commonjs-entries',
              buildStart() {
                for (const id of Object.keys(cjsFiles)) {
                  this.emitFile({
                    type: 'chunk',
                    id: './' + id,
                    fileName: id.replace(/\.cjs$/, '.js'),
                  });
                }
              },
            },
          ],
        },
        {
          ...fileNames,
          format: 'es',
          minifyInternalExports: false,
          strictExecutionOrder: true,
          codeSplitting: {
            groups: [{ name: 'fused', test: /\.cjs$/, includeDependenciesRecursively: false }],
          },
        },
      );
      for (const fileName of ['top.js', 'middle.js', 'base.js']) {
        expect(files).toContain(fileName);
        await access(path.join(dir, fileName));
      }

      // Node returns a module namespace when require() loads the emitted ESM entry.
      for (const skip of [true, false]) {
        const setup = `globalThis.skip = ${skip};\n`;
        expect(runNode(dir, setup + "console.log((await import('./middle.js')).default);")).toBe(
          runNode(cwd, setup + "console.log((await import('./middle.cjs')).default);"),
        );
        expect(
          runNode(dir, setup + requireSetup + "console.log(require('./middle.js').default);"),
        ).toBe(runNode(cwd, setup + requireSetup + "console.log(require('./middle.cjs'));"));
      }
    } finally {
      await rm(cwd, { recursive: true, force: true });
    }
  });
}
