import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import vm from 'node:vm';
import { rolldown } from 'rolldown';
import type { InputOptions, OutputOptions, RolldownLog } from 'rolldown';
import { afterAll, describe, expect, test } from 'vitest';

// A build that `experimental.importDefer` does not support lowers each deferred import to a normal
// import. An async-order fallback can split an ESM chunk to preserve evaluation order.
// Other fallbacks keep the option-off output. The warnings identify the reason.

const LOG_JS = 'export const log = [];\n';
const X_JS = "import { log } from './log.js';\nlog.push('x');\nexport const value = 1;\n";
const MAIN_JS = "import defer * as ns from './x.js';\nexport const read = () => ns.value;\n";
// The closure of `x.js` has a module with top-level await. An import after the deferred import
// can start synchronously if its dependencies can be wrapped.
const AFTER_ASYNC_DEFER = {
  'x.js': "import './t.js';\n" + X_JS,
  't.js': 'await 0;\n',
  'y.js': "import { log } from './log.js';\nlog.push('y');\n",
};
const AFTER_ASYNC_DEFER_REASON =
  'an import in `main.js` comes after a deferred import of a module that has a top-level `await` or imports one';
const EXTERNAL_MAIN_JS = "import defer * as ns from 'ext';\nexport const read = () => ns.value;\n";
const EXTERNAL_REASON = (format: 'iife' | 'umd') =>
  `a deferred import evaluates the external module \`ext\`, and \`${format}\` output gets that module as a global or as a wrapper argument`;
const EXTERNAL_STAR_X_JS = "export * from 'ext';\n" + X_JS;
const EXTERNAL_STAR_REASON =
  'a deferred import evaluates the external module `ext` through `export *`, and the `cjs` output file of an entry module loads the external modules of its `export *` when the file loads';

interface Case {
  name: string;
  files: Record<string, string>;
  input?: InputOptions['input'];
  inputOptions?: InputOptions;
  output?: OutputOptions;
  // A text of the warning when the build falls back. `undefined` when the build keeps the deferral.
  reason?: string;
}

const cases: Case[] = [
  {
    name: 'inline chunks with an external dependency in the deferred closure',
    files: { 'main.js': MAIN_JS, 'x.js': "import 'ext';\n" + X_JS },
    inputOptions: { preserveEntrySignatures: false, external: ['ext'] },
    output: { codeSplitting: { inlineChunks: { maxSize: 4096 } } },
    reason: 'a deferred import evaluates the external module `ext`',
  },
  {
    name: 'a non-recursive group can reach itself through an ungrouped dependency',
    files: {
      'main.js': MAIN_JS,
      'x.js': "import './child.js'; export const value = 1;",
      'child.js': "import './x.js'; console.log('child');",
    },
    inputOptions: { preserveEntrySignatures: 'allow-extension' },
    output: {
      codeSplitting: {
        groups: [{ name: 'x', test: /[\\/]x\.js$/, includeDependenciesRecursively: false }],
      },
    },
    reason: 'a code splitting group sets `includeDependenciesRecursively: false`',
  },
  {
    name: 'a callback can put the importer and a dependency in a non-recursive group',
    files: { 'main.js': MAIN_JS },
    inputOptions: { preserveEntrySignatures: 'allow-extension' },
    output: {
      codeSplitting: {
        includeDependenciesRecursively: false,
        groups: [{ name: 'mixed', test: (id) => !id.endsWith('x.js') }],
      },
    },
    reason: 'a code splitting group sets `includeDependenciesRecursively: false`',
  },
  ...[
    ['anonymous default function', 'export default function () { return ns.value; }'],
    ['re-exported namespace', 'export { ns as default };'],
  ].map(([name, declaration]) => ({
    name: `preserved importer cycle with a suspending dependency (${name})`,
    files: {
      'main.js': `import defer * as ns from './x.js';\nimport './reader.js';\n${declaration}\n`,
      'x.js': "import './async.js'; export const value = 1;",
      'async.js': 'await 0;',
      'reader.js': "import value from './main.js';\nconsole.log(value);\n",
    },
    output: { preserveModules: true },
    reason: 'a static import cycle can access the deferred namespace in `main.js`',
  })),
  {
    name: 'a preserved CommonJS factory can require the reader again',
    files: {
      'main.js': "import defer * as ns from './x.cjs'; import './reader.js'; export { ns };",
      'reader.js': "import { ns } from './main.js'; console.log(ns.value);",
      'x.cjs': "require('./reader.js'); exports.value = 1;",
    },
    output: { preserveModules: true },
    reason: 'a static import cycle can access the deferred namespace in `main.js`',
  },
  {
    name: 'a preserved deferred host reaches back into the reader',
    files: {
      'main.js':
        "import defer * as ns from './x.js'; import './reader.js'; export function read() { return ns.value; }",
      'reader.js': "import { read } from './main.js'; console.log(read);",
      'x.js': "import './reader.js'; export const value = 1;",
    },
    output: { preserveModules: true },
    reason: 'a static import cycle can access the deferred namespace in `main.js`',
  },
  {
    name: 'a later sibling that statically imports an external cannot run in the importer',
    files: {
      'main.js': MAIN_JS + "import './y.js';",
      ...AFTER_ASYNC_DEFER,
      'y.js': "import 'ext';" + AFTER_ASYNC_DEFER['y.js'],
    },
    inputOptions: { external: ['ext'] },
    output: { preserveModules: true },
    reason: AFTER_ASYNC_DEFER_REASON,
  },
  {
    // With more than one chunk, the file of `main.js` imports `ext` before its body prepares the
    // deferred import.
    name: 'an import of an external module after a deferred import of a module with top-level await',
    files: { 'main.js': MAIN_JS + "import 'ext';\n", ...AFTER_ASYNC_DEFER },
    inputOptions: { external: ['ext'] },
    output: { preserveModules: true },
    reason: AFTER_ASYNC_DEFER_REASON,
  },
  {
    name: 'a native import after a nested preparation needs a separate loader boundary',
    files: {
      'main.js': "import './middle.js'; import 'ext';",
      'middle.js': MAIN_JS,
      ...AFTER_ASYNC_DEFER,
    },
    inputOptions: { external: ['ext'] },
    output: { preserveModules: true },
    reason: 'the imports in `main.js` can start a later dependency',
  },
  {
    name: 'external target, iife output',
    files: { 'main.js': EXTERNAL_MAIN_JS },
    inputOptions: { external: ['ext'] },
    output: { format: 'iife', name: 'lib', globals: { ext: 'Ext' } },
    reason: EXTERNAL_REASON('iife'),
  },
  {
    name: 'external target, umd output',
    files: { 'main.js': EXTERNAL_MAIN_JS },
    inputOptions: { external: ['ext'] },
    output: { format: 'umd', name: 'lib', globals: { ext: 'Ext' } },
    reason: EXTERNAL_REASON('umd'),
  },
  {
    name: 'external module in the closure',
    files: { 'main.js': MAIN_JS, 'x.js': "import 'ext';\n" + X_JS },
    inputOptions: { external: ['ext'] },
    reason:
      'a deferred import evaluates the external module `ext`, and `esm` output imports that module at the start of the chunk',
  },
  {
    name: 'another entry can load the shared host before the eager external',
    files: {
      'main.js': "import 'ext';" + MAIN_JS,
      'other.js': MAIN_JS,
      'x.js': "import 'ext';" + X_JS,
    },
    input: ['main.js', 'other.js'],
    inputOptions: { external: ['ext'] },
    reason: 'a deferred import evaluates the external module `ext`',
  },
  {
    name: 'a later eager external cannot move ahead of a sibling',
    files: {
      'main.js': MAIN_JS + "import 'middle'; import 'ext';",
      'x.js': "import 'ext';" + X_JS,
    },
    inputOptions: { external: ['ext', 'middle'] },
    reason: 'a deferred import evaluates the external module `ext`',
  },
  {
    name: 'external module in the closure, umd output',
    files: { 'main.js': MAIN_JS, 'x.js': "import 'ext';\n" + X_JS },
    inputOptions: { external: ['ext'] },
    output: { format: 'umd', name: 'lib', globals: { ext: 'Ext' } },
    reason: EXTERNAL_REASON('umd'),
  },
  {
    // The file of `x.js` loads `ext` for its `export *` when the file loads.
    name: 'export * of an external module in a deferred closure, cjs output with preserveModules',
    files: { 'main.js': MAIN_JS, 'x.js': EXTERNAL_STAR_X_JS },
    inputOptions: { external: ['ext'] },
    output: { format: 'cjs', preserveModules: true },
    reason: EXTERNAL_STAR_REASON,
  },
  {
    // The chunk of the target `x.js` loads `ext` for its `export *` when the chunk loads.
    name: 'export * of an external module in the target of import.defer(), cjs output',
    files: {
      'main.js': "export const load = () => import.defer('./x.js');\n",
      'x.js': EXTERNAL_STAR_X_JS,
    },
    inputOptions: { external: ['ext'] },
    output: { format: 'cjs' },
    reason: EXTERNAL_STAR_REASON,
  },
];

// A build with one of these shapes keeps the deferral. Each case calls exports of the entry, and
// gives the value and the log after each call. The deferred modules run at the first read, not at
// the load of the entry.
const LOGGED_MAIN = (target: string, extra = '') =>
  `import defer * as ns from '${target}';\nexport { log } from './log.js';\nexport const read = () => ns.value;\n${extra}`;

interface KeptCase {
  name: string;
  files: Record<string, string>;
  input?: InputOptions['input'];
  inputOptions?: InputOptions;
  output?: OutputOptions;
  // A text of each warning of the build.
  warnings?: string[];
  steps: [name: string, value: unknown, log: string[]][];
}

const OTHER_JS = 'export const other = 1;\n';

const keptCases: KeptCase[] = [
  {
    name: 'CommonJS target',
    files: {
      'main.js': LOGGED_MAIN('./x.cjs'),
      'x.cjs': "require('./log.js').log.push('x');\nexports.value = 1;\n",
    },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'import.defer() of a CommonJS module',
    files: {
      'main.js': LOGGED_MAIN(
        './x.js',
        `let dynamic;
        export const load = async () => { dynamic = await import.defer('./c.cjs'); return dynamic.then === undefined; };
        export const value = () => dynamic.value;`,
      ),
      'c.cjs': "require('./log.js').log.push('c'); exports.value = 2;",
    },
    steps: [
      ['load', true, []],
      ['value', 2, ['c']],
      ['read', 1, ['c', 'x']],
    ],
  },
  {
    name: 'import.defer() of a script promoted to CommonJS without code splitting',
    files: {
      'main.js': LOGGED_MAIN(
        './x.js',
        `let dynamic;
        export const load = async () => { dynamic = await import.defer('./c.js'); return !!globalThis.c; };
        export const value = () => { dynamic.default; return globalThis.c; };`,
      ),
      'c.js': 'globalThis.c = 1;',
    },
    output: { codeSplitting: false },
    steps: [
      ['load', false, []],
      ['value', 1, []],
      ['read', 1, ['x']],
    ],
  },
  {
    name: 'a preserved CommonJS target',
    files: {
      'main.js': LOGGED_MAIN('./x.cjs'),
      'x.cjs': "require('./log.js').log.push('x'); exports.value = 1;",
    },
    output: { preserveModules: true },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'a required script in a preserved deferred closure',
    files: {
      'main.js': LOGGED_MAIN('./x.js'),
      'x.js': "require('./c.js'); log.push(globalThis.c);\n" + X_JS,
      'c.js': "globalThis.c = 'c';",
    },
    output: { preserveModules: true },
    steps: [['read', 1, ['c', 'x']]],
  },
  {
    name: 'a CommonJS user entry in a deferred closure',
    files: {
      'main.js': LOGGED_MAIN('./x.cjs'),
      'x.cjs': "require('./log.js').log.push('x'); exports.value = 1;",
    },
    input: ['main.js', 'x.cjs'],
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'CommonJS module in the closure',
    files: {
      'main.js': LOGGED_MAIN('./x.js'),
      'x.js': "import './c.cjs';\n" + X_JS,
      'c.cjs': "require('./log.js').log.push('c');\n",
    },
    steps: [['read', 1, ['c', 'x']]],
  },
  {
    name: 'JSON target',
    files: { 'main.js': LOGGED_MAIN('./data.json'), 'data.json': '{ "value": 1 }\n' },
    steps: [['read', 1, []]],
  },
  {
    name: 'text target',
    files: {
      'main.js':
        "import defer * as ns from './a.txt';\nexport { log } from './log.js';\nexport const read = () => ns.default;\n",
      'a.txt': 'text',
    },
    steps: [['read', 'text', []]],
  },
  {
    name: 'a closure module that require() loads',
    files: {
      'main.js': LOGGED_MAIN('./x.js', "export const required = () => require('./x.js').value;\n"),
    },
    steps: [
      ['required', 1, ['x']],
      ['read', 1, ['x']],
    ],
  },
  {
    name: 'a closure module with require()',
    files: {
      'main.js': LOGGED_MAIN('./x.js', 'export const readY = () => ns.y();\n'),
      'x.js': X_JS + "export const y = () => require('./y.js').y;\n",
      'y.js': "import { log } from './log.js';\nlog.push('y');\nexport const y = 2;\n",
    },
    steps: [
      ['read', 1, ['x']],
      ['readY', 2, ['x', 'y']],
    ],
  },
  {
    // The early evaluation of a builtin module is not observable.
    name: 'a closure module that imports a builtin module',
    files: {
      'main.js': LOGGED_MAIN('./x.js'),
      'x.js': "import { sep } from 'node:path';\n" + X_JS + 'export const s = sep;\n',
    },
    inputOptions: { external: ['node:path'] },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'a cycle through the deferred import',
    files: { 'main.js': LOGGED_MAIN('./x.js'), 'x.js': "import './main.js';\n" + X_JS },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'a cycle that only the deferred import reaches',
    files: {
      'main.js': LOGGED_MAIN('./x.js'),
      'x.js': "import './y.js';\n" + X_JS,
      'y.js': "import { log } from './log.js';\nimport './x.js';\nlog.push('y');\n",
    },
    steps: [['read', 1, ['y', 'x']]],
  },
  {
    name: 'two entries',
    files: { 'main.js': LOGGED_MAIN('./x.js'), 'other.js': OTHER_JS },
    input: ['main.js', 'other.js'],
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'two entries of one module',
    files: { 'main.js': LOGGED_MAIN('./x.js') },
    input: { a: 'main.js', b: 'main.js' },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'an emitted chunk',
    files: { 'main.js': LOGGED_MAIN('./x.js'), 'other.js': OTHER_JS },
    inputOptions: {
      plugins: [
        {
          name: 'emit-chunk',
          buildStart() {
            this.emitFile({ type: 'chunk', id: './other.js' });
          },
        },
      ],
    },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'preserved importer with a self-import',
    files: {
      'main.js':
        "import './main.js';\nimport defer * as ns from './x.js';\nexport { log } from './log.js';\nexport function read() { return ns.value; }\n",
    },
    output: { preserveModules: true },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'preserved importer in a cycle with only a lexical export',
    files: {
      'main.js': "import './reader.js';\n" + LOGGED_MAIN('./x.js'),
      'reader.js': "import './main.js';\n",
    },
    output: { preserveModules: true },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'preserveModules',
    files: { 'main.js': LOGGED_MAIN('./x.js') },
    output: { preserveModules: true },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'code splitting groups',
    files: { 'main.js': LOGGED_MAIN('./x.js') },
    output: { codeSplitting: { groups: [{ name: 'shared', test: /log\.js/ }] } },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'manualChunks',
    files: { 'main.js': LOGGED_MAIN('./x.js') },
    output: { manualChunks: (id) => (id.endsWith('log.js') ? 'shared' : undefined) },
    steps: [['read', 1, ['x']]],
  },
  {
    name: 'import()',
    files: {
      'main.js': LOGGED_MAIN(
        './x.js',
        "export const load = async () => (await import('./other.js')).other;\n",
      ),
      'other.js': OTHER_JS,
    },
    steps: [
      ['load', 1, []],
      ['read', 1, ['x']],
    ],
  },
  {
    name: 'import() of a deferred module',
    files: {
      'main.js': LOGGED_MAIN(
        './x.js',
        "export const load = async () => (await import('./x.js')).value;\n",
      ),
    },
    // The deferred import is a static import, so `x.js` stays in the chunk of `main.js`.
    warnings: ['x.js is dynamically imported by main.js but also statically imported by main.js'],
    steps: [
      ['load', 1, ['x']],
      ['read', 1, ['x']],
    ],
  },
  {
    name: 'import.defer()',
    files: {
      'main.js': LOGGED_MAIN(
        './x.js',
        "let other;\nexport const load = async () => ((other = await import.defer('./other.js')), 0);\nexport const readOther = () => other.other;\n",
      ),
      'other.js': "import { log } from './log.js';\nlog.push('other');\n" + OTHER_JS,
    },
    steps: [
      ['load', 0, []],
      ['readOther', 1, ['other']],
      ['read', 1, ['other', 'x']],
    ],
  },
  {
    name: 'new URL() in a closure module',
    files: {
      'main.js': LOGGED_MAIN('./x.js', 'export const readUrl = () => ns.url;\n'),
      'x.js':
        X_JS +
        "export const url = new URL('./a.svg', import.meta.url).pathname.split('/').pop();\n",
      'a.svg': '<svg xmlns="http://www.w3.org/2000/svg"/>\n',
    },
    steps: [['readUrl', 'a.svg', ['x']]],
  },
];

const roots: string[] = [];
afterAll(() => {
  for (const root of roots) {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

function writeFiles(files: Record<string, string>): string {
  // The real path: the module ids are real paths, and the names in the output are relative to
  // `cwd`.
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-import-defer-')));
  roots.push(root);
  const all = { 'log.js': LOG_JS, 'x.js': X_JS, ...files };
  for (const [name, content] of Object.entries(all)) {
    fs.writeFileSync(path.join(root, name), content);
  }
  return root;
}

interface BuildResult {
  output: { fileName: string; content: string }[];
  warnings: RolldownLog[];
  buildEndError: string | undefined;
  error: string | undefined;
}

async function build(root: string, c: Case, importDefer: boolean): Promise<BuildResult> {
  const warnings: RolldownLog[] = [];
  let buildEndError: string | undefined;
  let error: string | undefined;
  let output: BuildResult['output'] = [];
  const bundle = await rolldown({
    input: c.input ?? 'main.js',
    cwd: root,
    ...c.inputOptions,
    plugins: [
      c.inputOptions?.plugins,
      {
        name: 'record-build-end',
        buildEnd(err) {
          buildEndError = err?.message;
        },
      },
    ],
    experimental: { importDefer },
    onLog(level, log) {
      if (level === 'warn') {
        warnings.push(log);
      }
    },
  });
  try {
    const result = await bundle.generate(c.output);
    output = result.output.map((item) => ({
      fileName: item.fileName,
      content: item.type === 'chunk' ? item.code : String(item.source),
    }));
  } catch (e) {
    error = (e as Error).message;
  } finally {
    await bundle.close();
  }
  return { output, warnings, buildEndError, error };
}

// Runs the entry in a new Node.js process, and calls the exports of `steps` in this order.
function run(root: string, output: BuildResult['output'], steps: string[]): unknown {
  const dir = path.join(root, 'out');
  for (const file of output) {
    fs.mkdirSync(path.dirname(path.join(dir, file.fileName)), { recursive: true });
    fs.writeFileSync(path.join(dir, file.fileName), file.content);
  }
  const entry = output[0].fileName;
  const url = pathToFileURL(path.join(dir, entry)).href;
  const script = `
    const ns = await import(${JSON.stringify(url)});
    const m = ${JSON.stringify(entry)}.endsWith('.cjs') ? ns.default : ns;
    const result = { before: [...m.log], steps: [] };
    for (const name of ${JSON.stringify(steps)}) result.steps.push([await m[name](), [...m.log]]);
    console.log(JSON.stringify(result));
  `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// The parts of the warnings that must be the same with the option on and off. A fallback adds its
// warnings after the scan, so the order can differ.
const positions = (logs: RolldownLog[]) =>
  logs
    .map((log) => ({ code: log.code, id: log.id, loc: log.loc, pos: log.pos }))
    .sort((a, b) => `${a.id}:${a.pos}:${a.code}`.localeCompare(`${b.id}:${b.pos}:${b.code}`));

describe('import defer fallback', () => {
  test.each(cases)('$name', async (c) => {
    const root = writeFiles(c.files);
    const off = await build(root, c, false);
    const on = await build(root, c, true);
    expect(off.error).toBeUndefined();
    expect(on.error).toBeUndefined();
    expect(on.output).toStrictEqual(off.output);
    expect(positions(on.warnings)).toStrictEqual(positions(off.warnings));
    const deferWarnings = on.warnings.filter((log) => log.code === 'UNSUPPORTED_FEATURE');
    expect(deferWarnings.some((log) => log.message.includes(c.reason!))).toBe(true);
  });

  test.each([false, true])(
    'a synchronous sibling starts while the deferred target waits, read %s',
    async (read) => {
      const c: Case = {
        name: 'synchronous sibling',
        files: {
          'main.js':
            MAIN_JS + `import './y.js'; export { log } from './log.js'; ${read ? 'ns.value;' : ''}`,
          ...AFTER_ASYNC_DEFER,
        },
      };
      const root = writeFiles(c.files);
      const off = await build(root, c, false);
      const on = await build(root, c, true);
      expect(on.warnings).toStrictEqual([]);
      expect(run(root, on.output, ['read'])).toStrictEqual({
        before: read ? ['y', 'x'] : ['y'],
        steps: [[1, ['y', 'x']]],
      });
      expect(run(root, off.output, [])).toStrictEqual({ before: ['x', 'y'], steps: [] });
    },
  );

  test('a write with the option off and in a fallback', async () => {
    const c: Case = {
      name: 'write',
      files: {
        'main.js': "import defer * as ns from './x.js';\nimport './y.js';\nns.value = 2;\n",
        ...AFTER_ASYNC_DEFER,
        'y.js': "import './t.js';" + AFTER_ASYNC_DEFER['y.js'],
      },
    };
    const root = writeFiles(c.files);
    const off = await build(root, c, false);
    const on = await build(root, c, true);
    expect(off.error).toContain('ASSIGN_TO_IMPORT');
    expect(on.error).toStrictEqual(off.error);
    expect(on.buildEndError).toStrictEqual(off.buildEndError);
    expect(on.buildEndError).toContain('ASSIGN_TO_IMPORT');
  });

  test.each([
    { name: 'esm output', output: { format: 'esm' } as OutputOptions },
    { name: 'cjs output', output: { format: 'cjs' } as OutputOptions },
  ])('a build with one chunk keeps the deferral: $name', async ({ output }) => {
    const c: Case = {
      name: 'supported',
      files: { 'main.js': LOGGED_MAIN('./x.js') },
      output: { ...output, entryFileNames: output.format === 'cjs' ? '[name].cjs' : '[name].mjs' },
    };
    const root = writeFiles(c.files);
    const off = await build(root, c, false);
    const on = await build(root, c, true);
    expect(on.warnings).toStrictEqual([]);
    expect(off.warnings.map((log) => log.code)).toStrictEqual(['UNSUPPORTED_FEATURE']);
    expect(on.output).not.toStrictEqual(off.output);
    expect(on.output).toHaveLength(1);
    expect(run(root, on.output, ['read'])).toStrictEqual({ before: [], steps: [[1, ['x']]] });
  });

  test.each(['iife', 'umd'] as const)(
    'a dynamic external uses the native loader in %s',
    async (format) => {
      const files = {
        'main.js':
          "export const load = () => import.defer('ext', { with: { type: 'json' } }); export const plain = () => import.defer('other');",
      };
      const on = await build(
        writeFiles(files),
        {
          name: format,
          files,
          inputOptions: { external: ['ext', 'other'] },
          output: { format, name: 'lib', paths: { ext: './data.json' } },
        },
        true,
      );
      expect(on.error).toBeUndefined();
      expect(on.warnings).toStrictEqual([]);
      const code = on.output[0].content;
      expect(code).toContain('import.defer("./data.json",');
      expect(code).toContain('type: "json"');
      expect(code).toContain('import.defer("other")');
    },
  );

  test.each(['iife', 'umd'] as const)(
    'a deferred module can use an initial external in %s',
    async (format) => {
      const files = {
        'main.js':
          "import { value } from 'ext'; export const start = value;" + LOGGED_MAIN('./x.js'),
        'x.js':
          "import { value as v } from 'ext'; import { log } from './log.js'; log.push('x'); export const value = v + 1;",
      };
      const on = await build(
        writeFiles(files),
        {
          name: format,
          files,
          inputOptions: { external: ['ext'] },
          output: { format, name: 'lib', globals: { ext: 'Ext' } },
        },
        true,
      );
      expect(on.error).toBeUndefined();
      expect(on.warnings).toStrictEqual([]);
      const Ext = { value: 1 };
      const context: {
        Ext: typeof Ext;
        lib?: { log: string[]; start: number; read: () => number };
      } = { Ext };
      vm.runInNewContext(on.output[0].content, context);
      const lib = context.lib!;
      expect(lib.start).toBe(1);
      expect([...lib.log]).toStrictEqual([]);
      Ext.value = 2;
      expect(lib.read()).toBe(3);
      expect([...lib.log]).toStrictEqual(['x']);
    },
  );

  // IIFE and UMD output make one chunk. The output sets the global `lib`.
  test.each(['iife', 'umd'] as const)('a build keeps the deferral: %s output', async (format) => {
    const c: Case = {
      name: format,
      files: { 'main.js': LOGGED_MAIN('./x.js') },
      output: { format, name: 'lib' },
    };
    const root = writeFiles(c.files);
    const on = await build(root, c, true);
    expect(on.error).toBeUndefined();
    expect(on.warnings).toStrictEqual([]);
    const context: { lib?: { log: string[]; read: () => unknown } } = {};
    vm.runInNewContext(on.output[0].content, context);
    const lib = context.lib!;
    expect([...lib.log]).toStrictEqual([]);
    expect(lib.read()).toBe(1);
    expect([...lib.log]).toStrictEqual(['x']);
  });

  test.each(
    keptCases.flatMap((c) => (['esm', 'cjs'] as const).map((format) => ({ ...c, format }))),
  )('a build keeps the deferral: $name, $format output', async (c) => {
    const root = writeFiles(c.files);
    const ext = c.format === 'esm' ? 'mjs' : 'cjs';
    const output: OutputOptions = {
      ...c.output,
      format: c.format,
      entryFileNames: `[name].${ext}`,
      chunkFileNames: `[name].${ext}`,
    };
    const on = await build(root, { ...c, output }, true);
    expect(on.error).toBeUndefined();
    expect(on.warnings.map((log) => log.message)).toStrictEqual(
      (c.warnings ?? []).map((text) => expect.stringContaining(text)),
    );
    expect(
      run(
        root,
        on.output,
        c.steps.map(([name]) => name),
      ),
    ).toStrictEqual({ before: [], steps: c.steps.map(([, value, log]) => [value, log]) });
  });
});
