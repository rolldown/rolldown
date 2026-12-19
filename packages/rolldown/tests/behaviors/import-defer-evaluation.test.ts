import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { rolldown } from 'rolldown';
import type { InputOptions, OutputChunk, OutputOptions } from 'rolldown';
import { expect, onTestFinished, test } from 'vitest';

async function bundle(
  files: Record<string, string>,
  {
    preserveEntrySignatures,
    ...output
  }: OutputOptions & Pick<InputOptions, 'preserveEntrySignatures'> = {},
  entries = ['main'],
  fallback: boolean | string = false,
  expectedChunks?: number,
  external?: string[],
) {
  const cwd = await mkdtemp(path.join(tmpdir(), 'rolldown-import-defer-'));
  onTestFinished(() => rm(cwd, { recursive: true, force: true }));
  for (const [name, source] of Object.entries(files)) {
    const file = path.join(cwd, name);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, source);
  }
  const ext = output.format === 'cjs' ? 'cjs' : 'mjs';
  const warnings: string[] = [];
  const build = await rolldown({
    cwd,
    input: Object.fromEntries(entries.map((name) => [name, `./${name}.mjs`])),
    ...(external ? { external } : {}),
    preserveEntrySignatures,
    experimental: { importDefer: true },
    onLog(level, log) {
      if (level === 'warn') warnings.push(log.message);
    },
  });
  let chunks: OutputChunk[] = [];
  try {
    const result = await build.write({
      dir: 'out',
      entryFileNames: `[name].${ext}`,
      chunkFileNames: `[name]-[hash].${ext}`,
      ...output,
    });
    chunks = result.output.filter((item): item is OutputChunk => item.type === 'chunk');
    if (expectedChunks !== undefined) {
      expect(chunks).toHaveLength(expectedChunks);
    }
  } finally {
    await build.close();
  }
  if (fallback) {
    expect(warnings.length).toBeGreaterThan(0);
    const reason = typeof fallback === 'string' ? fallback : 'would wait for them in sequence';
    for (const message of warnings) expect(message).toContain(reason);
  } else {
    expect(warnings).toEqual([]);
  }
  const run = (entry = 'main', args: string[] = []) =>
    execFileSync(process.execPath, [...args, `out/${entry}.${ext}`], {
      cwd,
      encoding: 'utf8',
      stdio: 'pipe',
      timeout: 10_000,
    })
      .trim()
      .split(/\r?\n/);
  return Object.assign(run, { chunks });
}

const waitsForRelease =
  "console.log('a start'); await new Promise(r => globalThis.release = r); console.log('a end');";

test.each([false, true])(
  'an eager import of a preserved deferred CommonJS target runs at its own position, strict %s',
  async (strictExecutionOrder) => {
    const run = await bundle(
      {
        'main.mjs': `import defer * as ns from './target.cjs';
        import './before.mjs';
        import value from './target.cjs';
        import './after.mjs';
        console.log(ns.default === value);`,
        'before.mjs': "console.log('before');",
        'target.cjs': "console.log('target'); module.exports = {};",
        'after.mjs': "console.log('after');",
      },
      { preserveModules: true, strictExecutionOrder },
    );
    expect(run()).toEqual(['before', 'target', 'after', 'true']);
  },
);

test('an eager reader in a cycle binds to a preserved CommonJS facade', async () => {
  const run = await bundle(
    {
      'main.mjs': `import target from './target.cjs';
      import './reader.mjs';
      export function read() { return target.value; }`,
      'reader.mjs': "import { read } from './main.mjs'; console.log(read());",
      'target.cjs': "console.log('target'); module.exports = { value: 42 };",
      'other.mjs':
        "import defer * as ns from './target.cjs'; export const read = () => ns.default.value;",
    },
    { preserveModules: true },
    ['main', 'other'],
  );
  expect(run()).toEqual(['target', '42']);
  expect(run('other')).toEqual(['']);
});

test.each([
  { format: 'esm' },
  { format: 'cjs', preserveModules: true, generatedCode: { profilerNames: true } },
  { format: 'esm', strictExecutionOrder: true, minify: true },
] satisfies OutputOptions[])(
  'a failed CommonJS factory never publishes partial exports, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': `import defer * as ns from './target.cjs';
      const proxy = ns;
      globalThis.failure = globalThis.falsy ? undefined : {};
      globalThis.inspect = () => console.log('partial', ns.default.value, proxy.default.value);
      for (const read of [() => ns.default, () => proxy.value, () => 'value' in ns, () => Object.keys(proxy)]) {
        try { console.log('unexpected', read()); }
        catch (error) { console.log('cached', error === globalThis.failure); }
      }`,
        'target.cjs': `console.log('factory');
      exports.value = 1;
      globalThis.inspect();
      throw globalThis.failure;`,
      },
      output,
    );
    const expected = ['factory', 'partial 1 1', ...Array(4).fill('cached true')];
    expect(run()).toEqual(expected);
    expect(run('main', ['--import', 'data:text/javascript,globalThis.falsy=true'])).toEqual(
      expected,
    );
  },
);

test('a single deferred CommonJS reader sees replaced exports after a recursive read', async () => {
  const run = await bundle({
    'main.mjs': `import defer * as ns from './target.cjs';
      const proxy = ns;
      globalThis.inspect = () => console.log('partial', ns.default.early, Object.keys(proxy).join(','));
      console.log('done', ns.default.value, Object.keys(proxy).join(','));`,
    'target.cjs': 'exports.early = 1; globalThis.inspect(); module.exports = { value: 2 };',
  });
  expect(run()).toEqual(['partial 1 default,early', 'done 2 default,value']);
});

test.each([
  { format: 'esm', strictExecutionOrder: true },
  { format: 'cjs', preserveModules: true, generatedCode: { profilerNames: true } },
] satisfies OutputOptions[])('reentrant reads of shared CommonJS exports, %j', async (output) => {
  const importer = `import defer * as ns from './target.cjs';
    export { ns };
    export const read = () => ns.default.value;
    export const has = () => 'value' in ns;`;
  const run = await bundle(
    {
      'first.mjs': importer,
      'second.mjs': importer,
      'target.cjs': `exports.early = true;
      globalThis.inspect();
      if (globalThis.replace) module.exports = {};
      module.exports.value = 1;`,
      'start.cjs': "exports.start = () => require('./target.cjs').value;",
      'main.mjs': `import * as first from './first.mjs';
      import * as second from './second.mjs';
      import starter from './start.cjs';
      const a = first.ns, b = second.ns;
      console.log('same', a === b);
      globalThis.inspect = () => {
        console.log('inner', second.read(), second.has(), b.default.early, Object.keys(b).join(','));
      };
      const value = globalThis.start === 'require' ? starter.start()
        : globalThis.start === 'proxy' ? a.default.value : first.read();
      console.log('outer', value, second.read(), second.has(), b.default.value, Object.keys(a).join(','));
    `,
    },
    output,
  );
  for (const start of ['read', 'proxy', 'require']) {
    for (const replace of [false, true]) {
      const setup = `data:text/javascript,globalThis.start = '${start}'; globalThis.replace = ${replace}`;
      expect(run('main', ['--import', setup])).toEqual([
        'same true',
        'inner undefined false true default,early',
        `outer 1 1 true 1 ${replace ? 'default,value' : 'default,early,value'}`,
      ]);
    }
  }
});

test.each([{}, { format: 'cjs' }] satisfies OutputOptions[])(
  'moved initializers follow eager import order, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': `import defer * as a from './a.mjs';
          import defer * as b from './b.mjs';
          import './b.mjs';
          import './a.mjs';
          import './c.mjs';`,
        'a.mjs': "console.log('a');",
        'b.mjs': "console.log('b');",
        'c.mjs': "console.log('c');",
      },
      output,
    );
    expect(run()).toEqual(['b', 'a', 'c']);
  },
);

test.each([false, true])('grouped eager order, transitive import %s', async (transitive) => {
  const run = await bundle(
    {
      'main.mjs': `import defer * as a from './a.mjs'; import './last.mjs'; ${transitive ? "import './b.mjs';" : ''} console.log('main', typeof a);`,
      'other.mjs': `import './last.mjs'; ${transitive ? '' : "import './a.mjs';"} console.log('other');`,
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last');",
      'b.mjs': "import './a.mjs'; console.log('b');",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last)\.mjs$/ }] } },
    ['main', 'other'],
  );
  expect(run()).toEqual(transitive ? ['last', 'a', 'b', 'main object'] : ['last', 'main object']);
  expect(run('other')).toEqual(transitive ? ['last', 'other'] : ['last', 'a', 'other']);
});

test('entries evaluate members of the same manual group in their own order', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as a from './a.mjs'; import './last.mjs'; console.log(typeof a);",
      'first.mjs': "import './a.mjs'; import './last.mjs';",
      'other.mjs': "import './last.mjs'; import './a.mjs';",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last');",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last)\.mjs$/ }] } },
    ['main', 'other', 'first'],
  );
  expect(run()).toEqual(['last', 'object']);
  expect(run('other')).toEqual(['last', 'a']);
  expect(run('first')).toEqual(['a', 'last']);
});

test('an import between grouped dependencies keeps its position through re-exports', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import './outside.mjs'; import './last.mjs'; console.log(typeof a);",
      'first.mjs': "import './barrel.mjs'; import './outside.mjs'; import './last.mjs';",
      'other.mjs': "import './last.mjs'; import './outside.mjs'; import './barrel.mjs';",
      'barrel.mjs': "export * from './a.mjs';",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last');",
      'outside.mjs': "console.log('outside');",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last)\.mjs$/ }] } },
    ['main', 'other', 'first'],
  );
  expect(run()).toEqual(['outside', 'last', 'object']);
  expect(run('other')).toEqual(['last', 'outside', 'a']);
  expect(run('first')).toEqual(['a', 'outside', 'last']);
});

test('a grouped sibling keeps independent dynamic imports on the native loader', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import { load } from './last.mjs'; console.log(typeof a); await load();",
      'first.mjs': "import './a.mjs'; import './last.mjs';",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last'); export const load = () => import('./async.mjs');",
      'async.mjs': "import './wait.mjs'; import './release.mjs'; console.log('async');",
      'wait.mjs': waitsForRelease,
      'release.mjs': "console.log('release'); globalThis.release();",
    },
    {
      codeSplitting: {
        groups: [
          { name: 'deps', test: /[\\/](a|last)\.mjs$/ },
          { name: 'wait', test: /[\\/]wait\.mjs$/ },
          { name: 'release', test: /[\\/]release\.mjs$/ },
        ],
      },
    },
    ['main', 'first'],
  );
  expect(run()).toEqual(['last', 'object', 'a start', 'release', 'a end', 'async']);
  expect(run('first')).toEqual(['a', 'last']);
});

test('a fourth entry can load an independent member of a conflicting group', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as a from './a.mjs'; import './last.mjs'; console.log(typeof a);",
      'first.mjs': "import './a.mjs'; import './last.mjs';",
      'other.mjs': "import './last.mjs'; import './a.mjs';",
      'fourth.mjs': "import './third.mjs';",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last');",
      'third.mjs': "console.log('third');",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last|third)\.mjs$/ }] } },
    ['main', 'other', 'first', 'fourth'],
    'separate chunks',
  );
  expect(run()).toEqual(['last', 'object']);
  expect(run('other')).toEqual(['last', 'a']);
  expect(run('first')).toEqual(['a', 'last']);
  expect(run('fourth')).toEqual(['third']);
});

test('the loader starts independent siblings of an async grouped module', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as a from './a.mjs'; import './last.mjs'; console.log(typeof a);",
      'first.mjs': "import './a.mjs'; import './last.mjs';",
      'other.mjs': "import './last.mjs'; import './a.mjs';",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "import './wait.mjs'; import './release.mjs'; console.log('last');",
      'wait.mjs': waitsForRelease,
      'release.mjs': "console.log('release'); globalThis.release();",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last)\.mjs$/ }] } },
    ['main', 'other', 'first'],
    'separate chunks',
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'last', 'object']);
  expect(run('first')).toEqual(['a', 'a start', 'release', 'a end', 'last']);
  expect(run('other')).toEqual(['a start', 'release', 'a', 'a end', 'last']);
});

test.each([false, true])(
  'an earlier chunk transitively waits for a group member, minify %s',
  async (minify) => {
    const run = await bundle(
      {
        'main.mjs': "import defer * as a from './a.mjs'; console.log('main', typeof a);",
        'first.mjs': "import './a.mjs'; import './last.mjs'; console.log('first');",
        'other.mjs': "import './relay.mjs'; import './a.mjs'; console.log('other');",
        'relay.mjs': "import './last.mjs'; console.log('relay');",
        'a.mjs':
          "globalThis.ready = true; globalThis.release?.(); console.log('a'); export const x = 1;",
        'last.mjs':
          "if (!globalThis.ready) await new Promise(r => globalThis.release = r); console.log('last');",
      },
      {
        minify,
        codeSplitting: {
          groups: [
            { name: 'deps', test: /[\\/](a|last)\.mjs$/ },
            { name: 'relay', test: /[\\/]relay\.mjs$/ },
          ],
        },
      },
      ['main', 'first', 'other'],
      'separate chunks',
    );
    expect(run()).toEqual(['main object']);
    expect(run('first')).toEqual(['a', 'last', 'first']);
    expect(run('other')).toEqual(['a', 'last', 'relay', 'other']);
  },
);

test.each([false, true])(
  'an eager sibling keeps its module scope, matching group %s',
  async (matches) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as a from './a.mjs'; import './last.mjs'; console.log('main', typeof a);",
        'first.mjs': "import './a.mjs'; import './last.mjs'; console.log('first');",
        'a.mjs': "console.log('a'); export const x = 1;",
        'last.mjs': "import './read.mjs'; console.log('last', typeof arguments);",
        'read.mjs': `
        try { (() => arguments)(); } catch (error) { console.log(error.name); }
        globalThis.arguments = 'global';
        console.log((() => arguments)(), (function () { return arguments.length })(1));
        delete globalThis.arguments;
      `,
      },
      {
        codeSplitting: {
          groups: [{ name: 'deps', test: matches ? /[\\/](a|last)\.mjs$/ : /[\\/]missing\.mjs$/ }],
        },
      },
      ['main', 'first'],
    );
    const sibling = ['ReferenceError', 'global 1', 'last undefined'];
    expect(run()).toEqual([...sibling, 'main object']);
    expect(run('first')).toEqual(['a', ...sibling, 'first']);
  },
);

test('eager re-exports keep both module scope and the request order of each entry', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import { y } from './later.mjs'; console.log('main', typeof a, y);",
      'first.mjs':
        "import * as a from './middle.mjs'; import { y } from './later.mjs'; console.log('first', typeof a, y);",
      'other.mjs':
        "import { y } from './later.mjs'; import * as a from './middle.mjs'; console.log('other', typeof a, y);",
      'a.mjs': "console.log('a'); export const x = 1;",
      'last.mjs': "console.log('last', typeof arguments); export const y = 2;",
      'middle.mjs': "export * from './a.mjs';",
      'later.mjs': "export * from './last.mjs';",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](a|last)\.mjs$/ }] } },
    ['main', 'first', 'other'],
  );
  expect(run()).toEqual(['last undefined', 'main object 2']);
  expect(run('first')).toEqual(['a', 'last undefined', 'first object 2']);
  expect(run('other')).toEqual(['last undefined', 'a', 'other object 2']);
});

test.each([false, true])(
  'private deferred requests prepare all async siblings together, minify %s',
  async (minify) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as ns from './target.mjs'; import defer * as extra from './extra.mjs'; console.log('main', ns.x, typeof extra);",
        'other.mjs': "console.log('other');",
        'target.mjs': "import './a.mjs'; import defer * as b from './b.mjs'; export const x = 1;",
        'a.mjs': waitsForRelease,
        'b.mjs': "console.log('b start'); await 0; console.log('b end');",
        'extra.mjs': "console.log('extra'); globalThis.release(); await 0;",
      },
      { minify },
      ['main', 'other'],
    );
    expect(run()).toEqual(['a start', 'b start', 'extra', 'b end', 'a end', 'main 1 object']);
    expect(run('other')).toEqual(['other']);
  },
);

test.each([
  'if (false) await 0;',
  'if (false) for await (const x of []) {}',
  'if (false) { await using x = null; }',
  'if (false) { class C { [await 0]() {} } }',
])('a removed top-level await still starts the deferred dependency, %s', async (source) => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as ns from './bridge.mjs'; console.log('main', typeof ns);",
      'bridge.mjs': "export * from './target.mjs'; console.log('lazy');",
      'target.mjs': `console.log('prepared'); ${source}`,
    },
    { minify: true },
  );
  expect(run()).toEqual(['prepared', 'main object']);
});

test.each([false, true])(
  'a throw before an unreachable await rejects preparation, dynamic %s',
  async (dynamic) => {
    const run = await bundle(
      {
        'main.mjs': dynamic
          ? "const ns = await import.defer('./target.mjs'); console.log('unreachable', typeof ns);"
          : "import defer * as ns from './target.mjs'; console.log('unreachable', typeof ns);",
        'target.mjs': "console.log('start'); throw undefined; await 0;",
      },
      { preserveModules: true },
    );
    expect(
      run('main', [
        '--input-type=module',
        '-e',
        "await import('./out/main.mjs').catch(e => console.log('caught', e));",
      ]),
    ).toEqual(['start', 'caught undefined']);
  },
);

test('nested awaits and text do not make a deferred module asynchronous', async () => {
  const run = await bundle({
    'main.mjs': "import defer * as ns from './target.mjs'; console.log('main', typeof ns);",
    'target.mjs': `
      console.log('await');
      export async function f() { await 0; }
      export const g = async () => await f();
      export class C { async h() { await 0; } }
    `,
  });
  expect(run()).toEqual(['main object']);
});

test.each([
  {},
  { codeSplitting: false },
  { preserveModules: true, minify: true },
  { strictExecutionOrder: true },
  { codeSplitting: { groups: [{ name: 'async', test: /[\\/](later|child|release)\.mjs$/ }] } },
])('a later private dependency can release both asynchronous branches, %j', async (output) => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as ns from './target.mjs'; import './later.mjs'; console.log('main', typeof ns);",
      'target.mjs': "import './wait.mjs'; console.log('lazy');",
      'wait.mjs': waitsForRelease,
      'later.mjs': "import './child.mjs'; import './release.mjs'; console.log('later');",
      'child.mjs': `console.log('child');
        await new Promise(resolve => globalThis.finish = resolve);
        console.log('child end');
        queueMicrotask(() => console.log('queued'));`,
      'release.mjs': "console.log('release'); globalThis.finish(); globalThis.release();",
    },
    output,
  );
  expect(run()).toEqual([
    'a start',
    'child',
    'release',
    'child end',
    'a end',
    'queued',
    'later',
    'main object',
  ]);
});

test.each([{}, { codeSplitting: false }, { preserveModules: true, strictExecutionOrder: true }])(
  'a private async cycle can return to the pending sibling, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as ns from './target.mjs'; import './later.mjs'; console.log('main', typeof ns);",
        'target.mjs': "import './wait.mjs'; console.log('lazy');",
        'wait.mjs': waitsForRelease,
        'later.mjs': `import './child.mjs';
        import './release.mjs';
        export function read() { return 'cycle'; }
        console.log('later');`,
        'child.mjs': `import './back.mjs';
        await new Promise(resolve => globalThis.finish = resolve);
        console.log('child');`,
        'back.mjs': "import { read } from './later.mjs'; console.log(read());",
        'release.mjs': "console.log('release'); globalThis.finish(); globalThis.release();",
      },
      output,
    );
    expect(run()).toEqual([
      'a start',
      'cycle',
      'release',
      'child',
      'a end',
      'later',
      'main object',
    ]);
  },
);

test('an independent importer makes an async cycle shared', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as ns from './target.mjs'; import './later.mjs'; console.log('main', typeof ns);",
      'target.mjs': 'await 0;',
      'other.mjs': "import './later.mjs'; console.log('other');",
      'later.mjs': "import './back.mjs'; await 0; console.log('later');",
      'back.mjs': "import './later.mjs'; console.log('back');",
    },
    {},
    ['main', 'other'],
    'comes after a deferred import',
  );
  expect(run('other')).toEqual(['back', 'later', 'other']);
});

test('a deferred and an eager request can observe the same pending evaluation', async () => {
  const run = await bundle({
    'main.mjs':
      "import defer * as ns from './a.mjs'; import './a.mjs'; console.log('main', ns.value);",
    'a.mjs': `console.log('a'); export const value = await 1;
      queueMicrotask(() => {
        console.log('first');
        queueMicrotask(() => console.log('second'));
      });`,
  });
  expect(run()).toEqual(['a', 'first', 'main 1', 'second']);
});

test.each([
  ['deferred first', "import defer * as a from './a.mjs'; import './b.mjs';", {}],
  [
    'eager first',
    "import './a.mjs'; import defer * as b from './b.mjs';",
    { strictExecutionOrder: true },
  ],
  [
    'both deferred',
    "import defer * as a from './a.mjs'; import defer * as b from './b.mjs';",
    { codeSplitting: false },
  ],
  [
    'one target',
    "import defer * as ns from './target.mjs';",
    { preserveModules: true, minify: true },
  ],
] as const)(
  'the last async dependency resumes the importer before the next microtask, %s',
  async (_, imports, output) => {
    const run = await bundle(
      {
        'main.mjs': `${imports} console.log('main');`,
        'target.mjs': "import './middle.mjs'; console.log('lazy');",
        'middle.mjs': "import './a.mjs'; import './b.mjs'; console.log('also lazy');",
        'a.mjs': `console.log('a'); await 0;
          queueMicrotask(() => {
            console.log('first');
            queueMicrotask(() => console.log('second'));
          });`,
        'b.mjs': "console.log('b'); await 0; console.log('done');",
      },
      output,
    );
    expect(run()).toEqual(['a', 'b', 'done', 'first', 'main', 'second']);
  },
);

test.each([
  {},
  { preserveModules: true, minify: true },
  { strictExecutionOrder: true },
  { codeSplitting: { groups: [{ name: 'deps', test: /[\\\\/](middle|release)\\.mjs$/ }] } },
])(
  'a nested preparation lets a later sibling start and resumes its parents together, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': "import './parent.mjs'; console.log('main');",
        'parent.mjs': "import './middle.mjs'; import './release.mjs'; console.log('parent');",
        'middle.mjs': `
        import defer * as ns from './target.mjs';
        console.log('middle', typeof ns);
        queueMicrotask(() => console.log('queued'));
      `,
        'target.mjs': "import './a.mjs'; console.log('lazy');",
        'a.mjs': waitsForRelease,
        'release.mjs':
          "console.log('release'); globalThis.release(); await 0; console.log('released');",
      },
      output,
    );
    expect(run()).toEqual([
      'a start',
      'release',
      'a end',
      'released',
      'middle object',
      'parent',
      'main',
      'queued',
    ]);
  },
);

test('an eager async chain and a deferred preparation share the startup walk', async () => {
  const run = await bundle({
    'main.mjs': `
      import './middle.mjs';
      import defer * as release from './release.mjs';
      import './release.mjs';
      console.log('main', typeof release);
    `,
    'middle.mjs':
      "import './a.mjs'; console.log('middle'); queueMicrotask(() => console.log('queued'));",
    'a.mjs': waitsForRelease,
    'release.mjs': "console.log('release'); globalThis.release(); await 0;",
  });
  expect(run()).toEqual(['a start', 'release', 'a end', 'middle', 'main object', 'queued']);
});

test.each([{}, { preserveModules: true }, { codeSplitting: false }])(
  'a scheduled dynamic entry rejects after jobs queued by the released dependency, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': `globalThis.failure = {};
          const result = import('./parent.mjs');
          console.log('returned');
          await result.catch(error => console.log('caught', error === globalThis.failure));`,
        'parent.mjs': `import defer * as ns from './wait.mjs';
          import './child.mjs';
          import './release.mjs';
          console.log('unreachable', typeof ns);`,
        'wait.mjs': waitsForRelease + "queueMicrotask(() => console.log('queued'));",
        'child.mjs': "console.log('child'); await 0;",
        'release.mjs': "console.log('release'); globalThis.release(); throw globalThis.failure;",
      },
      output,
    );
    expect(run('main', ['--unhandled-rejections=strict'])).toEqual([
      'returned',
      'a start',
      'child',
      'release',
      'a end',
      'queued',
      'caught true',
    ]);
  },
);

test.each([true, false])(
  'startup errors in a nested preparation reject the dynamic import, splitting %s',
  async (codeSplitting) => {
    const run = await bundle(
      {
        'main.mjs': `
          globalThis.failure = {};
          await import('./parent.mjs').catch(error => console.log(error === globalThis.failure));
        `,
        'parent.mjs': "import './middle.mjs'; import './later.mjs';",
        'middle.mjs': "import defer * as ns from './target.mjs'; console.log(typeof ns);",
        'target.mjs': "import './bad.mjs'; await 0;",
        'bad.mjs': "console.log('bad'); throw globalThis.failure;",
        'later.mjs': "console.log('unreachable');",
      },
      { codeSplitting },
    );
    expect(run('main', ['--unhandled-rejections=strict'])).toEqual(['bad', 'true']);
  },
);

test.each([
  { source: "import './bad.mjs'; await 0;", stdout: 'bad\n' },
  { source: "if (globalThis.Promise) throw new Error('boom'); await 0;", stdout: 'b\n' },
  { source: "await 0; throw new Error('boom');", stdout: 'b\n' },
])('a combined wait preserves the origin of a throw in $source', async ({ source, stdout }) => {
  const run = await bundle({
    'main.mjs':
      "import defer * as a from './a.mjs'; import defer * as b from './b.mjs'; console.log('main', typeof a, typeof b);",
    'a.mjs': source,
    'bad.mjs': "console.log('bad'); throw new Error('boom');",
    'b.mjs': "console.log('b'); await 0;",
  });
  expect(() => run()).toThrow(
    expect.objectContaining({ status: 1, stdout, stderr: expect.stringContaining('Error: boom') }),
  );
});

test.each([false, true])(
  'dynamic defer evaluates the gathered roots independently, code splitting %s',
  async (codeSplitting) => {
    for (const ownAwait of [false, true]) {
      const run = await bundle(
        {
          'main.mjs':
            "try { await import.defer('./target.mjs'); } catch (e) { console.log('caught', e.message); }",
          'target.mjs': ownAwait
            ? "import './bad.mjs'; import './b.mjs'; await 0; export const x = 1;"
            : "import './a.mjs'; import './b.mjs'; export const x = 1;",
          'a.mjs': "import './bad.mjs'; await 0;",
          'bad.mjs': "console.log('bad'); throw new Error('boom');",
          'b.mjs': "console.log('b'); await 0;",
        },
        { codeSplitting },
      );
      expect(run()).toEqual(ownAwait ? ['bad', 'caught boom'] : ['bad', 'b', 'caught boom']);
    }
  },
);

test('a pending dynamic root lets later roots start and reject independently', async () => {
  const run = await bundle({
    'main.mjs': `
      globalThis.failure = {};
      try { await import.defer('./target.mjs'); } catch (e) { console.log(e === globalThis.failure); }
    `,
    'target.mjs': "import './pending.mjs'; import './a.mjs'; import './b.mjs';",
    'pending.mjs': "console.log('pending'); await new Promise(() => {});",
    'a.mjs': "import './bad.mjs'; await 0;",
    'bad.mjs': "console.log('bad'); throw globalThis.failure;",
    'b.mjs': "console.log('b'); await 0; throw new Error('later');",
  });
  expect(run('main', ['--unhandled-rejections=strict'])).toEqual(['pending', 'bad', 'b', 'true']);
});

test('a synchronous failure stops the walk while an earlier request is pending', async () => {
  const run = await bundle({
    'main.mjs': `
      globalThis.failure = {};
      try { await import('./requests.mjs'); } catch (error) { console.log(error === globalThis.failure); }
    `,
    'requests.mjs': `
      import defer * as first from './pending.mjs';
      import defer * as second from './async.mjs';
      import defer * as last from './last.mjs';
      console.log('unreachable');
    `,
    'pending.mjs': "console.log('pending'); await new Promise(() => {});",
    'async.mjs': "export * from './bad.mjs'; await 0;",
    'bad.mjs': "console.log('bad'); throw globalThis.failure;",
    'last.mjs': "console.log('last'); await 0;",
  });
  expect(run()).toEqual(['pending', 'bad', 'true']);
});

test.each([
  'shared request',
  'shared request with an async parent',
  'unmatched group',
  'eager request between deferred imports',
])('async siblings start in source order (%s)', async (shape) => {
  const interleaved = shape === 'eager request between deferred imports';
  const shared = shape.startsWith('shared request');
  const run = await bundle(
    {
      'main.mjs': `import defer * as ns from './target.mjs'; ${interleaved ? "import './middle.mjs';" : ''} import defer * as extra from './extra.mjs'; console.log('main', ns.x, typeof extra);`,
      'other.mjs': `${shared ? "import './extra.mjs';" : ''} console.log('other');`,
      'target.mjs': `import './a.mjs'; import defer * as b from './b.mjs'; ${shape === 'shared request with an async parent' ? 'await 0;' : ''} export const x = 1;`,
      'a.mjs': waitsForRelease,
      'b.mjs': "console.log('b start'); globalThis.release(); await 0; console.log('b end');",
      'extra.mjs': 'await 0; export const x = 1;',
      'middle.mjs': "console.log('middle');",
    },
    shape === 'unmatched group'
      ? { codeSplitting: { groups: [{ name: 'deps', test: /missing/ }] } }
      : {},
    ['main', 'other'],
  );
  expect(run()).toEqual([
    'a start',
    'b start',
    ...(interleaved ? ['middle'] : []),
    'a end',
    'b end',
    'main 1 object',
  ]);
  expect(run('other')).toEqual(['other']);
});

test.each([
  [1, false],
  [1, true],
  [64, false],
  [64, true],
] as const)(
  '%i consumers of one async dependency share one file, minify %s',
  async (count, minify) => {
    const consumers = Array.from({ length: count }, (_, i) => `consumer-${i}.mjs`);
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as a from './a.mjs'; import './boot.mjs'; console.log('main', a.value);",
        'a.mjs':
          "console.log('start'); await 0; console.log('end'); queueMicrotask(() => console.log('settled')); export const value = 1;",
        'boot.mjs': consumers.map((file) => `import './${file}';`).join('\n'),
        ...Object.fromEntries(
          consumers.map((file, i) => [
            file,
            `import { value } from './a.mjs'; console.log('consumer', ${i}, value); ${i === 0 ? "queueMicrotask(() => console.log('consumer microtask'));" : ''}`,
          ]),
        ),
      },
      { minify },
      ['main'],
      'comes after a deferred import',
      2,
    );
    const expected = [
      'start',
      'end',
      'settled',
      ...consumers.map((_, i) => `consumer ${i} 1`),
      'main 1',
    ];
    expect(run()).toEqual([...expected, 'consumer microtask']);
    expect(
      run('main', [
        '--input-type=module',
        '-e',
        "import './out/main.mjs'; console.log('external importer')",
      ]),
    ).toEqual([...expected, 'external importer', 'consumer microtask']);
  },
);

test('keepNames restores function names inside async sibling scopes', async () => {
  const consumer = "import './a.mjs'; console.log(named.name); function named() {}";
  const run = await bundle(
    {
      'main.mjs': "import defer * as a from './a.mjs'; import './join.mjs'; console.log(typeof a);",
      'a.mjs': 'await 0;',
      'one.mjs': consumer,
      'two.mjs': consumer,
      'join.mjs': "import './one.mjs'; import './two.mjs';",
    },
    { keepNames: true, minify: true },
    ['main'],
    'comes after a deferred import',
    3,
  );
  expect(run()).toEqual(['named', 'named', 'object']);
});

test('a throw before a shared await stops an external importer’s later request', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import './consumer.mjs'; console.log(typeof a);",
      'a.mjs': "import './bad.mjs'; await 0;",
      'bad.mjs': "console.log('bad'); throw new Error('boom');",
      'consumer.mjs': "import './a.mjs'; console.log('consumer');",
      'later.mjs': "console.log('later');",
    },
    {},
    ['main'],
    'comes after a deferred import',
    3,
  );
  expect(() =>
    run('main', ['--input-type=module', '-e', "import './out/main.mjs'; import './later.mjs';"]),
  ).toThrow(
    expect.objectContaining({
      status: 1,
      stdout: 'bad\n',
      stderr: expect.stringContaining('Error: boom'),
    }),
  );
});

test('a shared await resumes ready siblings even when the first throws', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import './join.mjs'; console.log('main', typeof a);",
      'a.mjs': "await 0; console.log('a');",
      'first.mjs': "import './a.mjs'; console.log('first'); throw undefined;",
      'second.mjs':
        "import './a.mjs'; console.log('second', typeof arguments); throw Error('second');",
      'join.mjs': "import './first.mjs'; import './second.mjs'; console.log('join');",
    },
    {},
    ['main'],
    'comes after a deferred import',
    2,
  );
  expect(
    run('main', [
      '--input-type=module',
      '-e',
      "await import('./out/main.mjs').catch(e => console.log('caught', e))",
    ]),
  ).toEqual(['a', 'first', 'second undefined', 'caught undefined']);
});

test.each([
  {},
  { strictExecutionOrder: true },
  { preserveModules: true, minify: true },
  { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](wait|release)\.mjs$/ }] } },
])(
  'a later eager sibling deferred by another entry releases the wait (#12365), %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as ns from './wait.mjs'; import { value } from './release.mjs'; console.log('main', value, typeof ns);",
        'other.mjs': "import defer * as r from './release.mjs'; console.log('other', typeof r);",
        'wait.mjs': waitsForRelease,
        'release.mjs': "console.log('release'); globalThis.release(); export const value = 1;",
      },
      output,
      ['main', 'other'],
    );
    expect(run()).toEqual(['a start', 'release', 'a end', 'main 1 object']);
    expect(run('other')).toEqual(['other object']);
  },
);

test.each([
  { source: "import './bad.mjs'; await 0;", stdout: 'pending\nbad\n' },
  { source: "throw new Error('boom'); await 0;", stdout: 'pending\nlast\n' },
  {
    source: "if (globalThis.Promise) throw new Error('boom'); await 0;",
    stdout: 'pending\nlast\n',
  },
  { source: "await 0; throw new Error('boom');", stdout: 'pending\nlast\n' },
])('a mixed wait preserves the origin of a throw in $source', async ({ source, stdout }) => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as pending from './pending.mjs'; import './throw.mjs'; import './last.mjs'; console.log('unreachable');",
      'other.mjs':
        "import defer * as t from './throw.mjs'; import defer * as last from './last.mjs'; console.log(typeof t, typeof last);",
      'pending.mjs': "console.log('pending'); await new Promise(() => {});",
      'throw.mjs': source,
      'bad.mjs': "console.log('bad'); throw new Error('boom');",
      'last.mjs': "console.log('last');",
    },
    {},
    ['main', 'other'],
  );
  expect(() => run('main', ['--unhandled-rejections=strict'])).toThrow(
    expect.objectContaining({ status: 1, stdout, stderr: expect.stringContaining('Error: boom') }),
  );
});

test('a synchronous CommonJS sibling can export a thenable without adding a wait', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as ns from './wait.mjs'; import data from './release.cjs'; console.log('main', data.value, typeof ns);",
      'other.mjs':
        "import defer * as data from './release.cjs'; console.log('other', typeof data);",
      'wait.mjs': waitsForRelease,
      'release.cjs':
        "console.log('release'); globalThis.release(); exports.then = () => console.log('then'); exports.value = 1;",
    },
    {},
    ['main', 'other'],
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'main 1 object']);
  expect(run('other')).toEqual(['other object']);
});

test.each([
  {},
  { codeSplitting: false },
  { codeSplitting: false, strictExecutionOrder: true },
  { preserveModules: true },
  { codeSplitting: { groups: [{ name: 'wait', test: /[\\/]a\.mjs$/ }] } },
])('a synchronous sibling releases the only top-level await, %j', async (output) => {
  const run = await bundle(
    {
      'main.mjs':
        "import defer * as a from './a.mjs'; import './release.mjs'; console.log('main', typeof a);",
      'a.mjs': waitsForRelease,
      'release.mjs': "console.log('release', typeof arguments); globalThis.release();",
    },
    output,
  );
  expect(run()).toEqual(['a start', 'release undefined', 'a end', 'main object']);
});

test.each([/holder\.mjs$/, /main\.mjs$/, /\.mjs$/])(
  'a shared group cannot run the release before preparing its importer, %s',
  async (pattern) => {
    const run = await bundle(
      {
        'main.mjs': "import './holder.mjs'; console.log('main');",
        'holder.mjs':
          "import defer * as ns from './wait.mjs'; import './release.mjs'; console.log('holder', typeof ns);",
        'other.mjs': "import './release.mjs'; console.log('other');",
        'wait.mjs': waitsForRelease,
        'release.mjs': "console.log('release'); globalThis.release?.();",
      },
      { codeSplitting: { groups: [{ name: 'shared', test: pattern }] } },
      ['main', 'other'],
    );
    expect(run()).toEqual(['a start', 'release', 'a end', 'holder object', 'main']);
    expect(run('other')).toEqual(['release', 'other']);
    const shared = run.chunks.find((chunk) => chunk.name === 'shared')!;
    expect(shared.moduleIds.some((id) => id.endsWith('release.mjs'))).toBe(true);
    expect(shared.moduleIds.some((id) => id.endsWith('holder.mjs'))).toBe(false);
  },
);

test('a synchronous release reached through a re-export can start in another entry', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as x from './x.mjs'; import './y.mjs'; console.log(typeof x);",
      'other.mjs': "import './release.mjs'; console.log('other');",
      'x.mjs': "export * from './wait.mjs';",
      'y.mjs': "export * from './release.mjs';",
      'wait.mjs': waitsForRelease,
      'release.mjs': "console.log('release'); globalThis.release?.();",
    },
    { codeSplitting: { groups: [{ name: 'deps', test: /[\\/](wait|release)\.mjs$/ }] } },
    ['main', 'other'],
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'object']);
  expect(run('other')).toEqual(['release', 'other']);
});

test('a later deferred request can reject while an earlier request is pending', async () => {
  const run = await bundle({
    'main.mjs': "try { await import('./requests.mjs') } catch (e) { console.log(e.message) }",
    'requests.mjs':
      "import defer * as a from './a.mjs'; import defer * as b from './b.mjs'; console.log('unreachable');",
    'a.mjs': "console.log('waiting'); await new Promise(() => {});",
    'b.mjs': "console.log('rejecting'); await 0; throw new Error('failed');",
  });
  expect(run()).toEqual(['waiting', 'rejecting', 'failed']);
});

test.each([
  ['property', 'export function read() { return ns.value; }', 'import { read }', 'read()'],
  ['anonymous', 'export default function () { return ns; }', 'import read', 'read().value'],
  ['re-export', 'export { ns as read };', 'import { read }', 'read.value'],
  [
    'escape',
    'export function read() { return ns; }',
    'import { read }',
    'Object.prototype.toString.call(read())',
  ],
])(
  'a preserved cyclic reader can use an early deferred binding (%s)',
  async (kind, declaration, binding, read) => {
    for (const first of [false, true]) {
      const deferred = "import defer * as ns from './target.mjs';";
      const sibling = "import './reader.mjs';";
      const run = await bundle(
        {
          'main.mjs': `${first ? deferred + sibling : sibling + deferred} ${declaration} console.log('main');`,
          'reader.mjs': `${binding} from './main.mjs'; console.log('reader'); console.log(${read});`,
          'target.mjs':
            "import { value as v } from './dep.mjs'; console.log('target'); export const value = v + 1;",
          'dep.mjs': "console.log('dep'); export const value = 1;",
        },
        { preserveModules: true, minify: first },
      );
      expect(run()).toEqual(
        kind === 'escape'
          ? ['reader', '[object Deferred Module]', 'main']
          : ['reader', 'dep', 'target', '2', 'main'],
      );
    }
  },
);

test.each([
  {},
  { format: 'cjs', strictExecutionOrder: true },
  { preserveModules: true },
  { preserveModules: true, minify: true },
] satisfies OutputOptions[])(
  'a cyclic reader sees the CommonJS proxy before its importer runs, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': `
        import './reader.mjs';
        import defer * as ns from './target.cjs';
        export { ns };
        export function get() { return ns; }
        console.log('main', ns.value);
      `,
        'reader.mjs': `
        import { get, ns } from './main.mjs';
        const early = get();
        console.log('reader', typeof early, early === ns);
        console.log('keys', Object.keys(early).join(','));
      `,
        'target.cjs': "console.log('factory'); exports.value = 42; exports.extra = 1;",
      },
      output,
    );
    expect(run()).toEqual(['reader object true', 'factory', 'keys default,extra,value', 'main 42']);
  },
);

test('a preserved cycle can read a CommonJS property without a proxy', async () => {
  const run = await bundle(
    {
      'main.mjs': `
        import './reader.mjs';
        import defer * as ns from './target.cjs';
        export function read() { return ns.value; }
        console.log('main');
      `,
      'reader.mjs':
        "import { read } from './main.mjs'; console.log('reader'); console.log(read());",
      'target.cjs': "console.log('factory'); exports.value = 42;",
    },
    { preserveModules: true },
  );
  expect(run()).toEqual(['reader', 'factory', '42', 'main']);
  expect(run.chunks.some((chunk) => chunk.code.includes('__deferCJS'))).toBe(false);
});

test('a cyclic reader sees the deferred namespace before its importer evaluates', async () => {
  const run = await bundle({
    'main.mjs':
      "import './reader.mjs'; import defer * as ns from './target.mjs'; export function read() { return typeof ns; } console.log('main');",
    'reader.mjs': "import { read } from './main.mjs'; console.log('reader', read());",
    'target.mjs': "console.log('target'); export const x = 1;",
  });
  expect(run()).toEqual(['reader object', 'main']);
});

test.each([
  { format: 'esm', strictExecutionOrder: false },
  { format: 'cjs', strictExecutionOrder: true },
  { format: 'cjs', strictExecutionOrder: false },
  { format: 'esm', strictExecutionOrder: true },
] as const)(
  'a non-recursive group keeps its dependencies out of the importer, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as ns from './target.mjs'; console.log('main'); console.log(ns.x);",
        'target.mjs':
          "import { y } from './dep.mjs'; console.log('target'); export const x = y + 1;",
        'dep.mjs': "export { y } from './leaf.mjs';",
        'leaf.mjs': "console.log('leaf'); export const y = 1;",
      },
      {
        ...output,
        preserveEntrySignatures: 'allow-extension',
        codeSplitting: {
          groups: [
            { name: 'vendor', test: /[\\/]target\.mjs$/, includeDependenciesRecursively: false },
          ],
        },
      },
    );
    expect(run()).toEqual(['main', 'leaf', 'target', '2']);
    const vendor = run.chunks.find((chunk) => chunk.name === 'vendor')!;
    expect(vendor.moduleIds.some((id) => id.endsWith('target.mjs'))).toBe(true);
    expect(vendor.moduleIds.some((id) => id.endsWith('leaf.mjs'))).toBe(false);
    expect(vendor.imports).not.toContain(run.chunks.find((chunk) => chunk.isEntry)!.fileName);
  },
);

test.each([/absent\.mjs$/, /leaf\.mjs$/, /(target|leaf)\.mjs$/])(
  'non-recursive groups that already capture their dependencies, %s',
  async (pattern) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as ns from './target.mjs'; console.log('main'); console.log(ns.x);",
        'target.mjs': "import './leaf.mjs'; console.log('target'); export const x = 1;",
        'leaf.mjs': "console.log('leaf');",
      },
      {
        preserveEntrySignatures: 'allow-extension',
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [{ name: 'vendor', test: pattern }],
        },
      },
    );
    expect(run()).toEqual(['main', 'leaf', 'target', '1']);
  },
);

test.each(['group size', 'global size', 'entries-aware merge'])(
  'chunk cycle from %s',
  async (mode) => {
    const merged = mode === 'entries-aware merge';
    const run = await bundle(
      {
        'main.mjs': `import './src/left/reporter.mjs'; ${merged ? "import './src/extra.mjs';" : ''} console.log('main');`,
        'fpage.mjs': "import './src/right/deferrer.mjs';",
        'tpage.mjs':
          "import { x } from './src/left/target.mjs'; import './src/extra.mjs'; console.log(x());",
        'src/extra.mjs': "console.log('extra');",
        'src/left/reporter.mjs':
          "import { value } from '../right/deferrer.mjs'; console.log('reporter', value);",
        // Keep these two modules above the merge threshold so only the smaller subgroups move.
        'src/left/target.mjs':
          'export function x() { return 1; }' + (merged ? '//' + 't'.repeat(180) : ''),
        'src/right/deferrer.mjs':
          "import defer * as ns from '../left/target.mjs'; console.log('deferrer', ns.x()); export const value = 'deferrer';" +
          (merged ? '//' + 'f'.repeat(180) : ''),
      },
      {
        codeSplitting: {
          maxSize: mode === 'global size' ? 150 : undefined,
          groups: [
            {
              name: 'shared',
              test: /[\\/]src[\\/]/,
              maxSize: mode === 'group size' ? 150 : undefined,
              entriesAware: merged,
              entriesAwareMergeThreshold: merged ? 130 : undefined,
            },
          ],
        },
      },
      merged ? ['main', 'fpage', 'tpage'] : ['main'],
    );
    expect(run()).toEqual([
      'deferrer 1',
      'reporter deferrer',
      ...(merged ? ['extra'] : []),
      'main',
    ]);
    if (merged) {
      expect(run('fpage')).toEqual(['deferrer 1']);
      expect(run('tpage')).toEqual(['extra', '1']);
    }
  },
);

test.each([false, true])(
  'async preparation with replaced Promise and Array.prototype.forEach, minify %s',
  async (minify) => {
    const run = await bundle(
      {
        'main.mjs': "import defer * as ns from './target.mjs'; console.log('main', ns.x);",
        'target.mjs':
          "import './a.mjs'; import './b.mjs'; console.log('target'); export const x = 1;",
        'a.mjs': "console.log('a start'); await 0; console.log('a end');",
        'b.mjs': "console.log('b start'); await 0; console.log('b end');",
        'setup.mjs': `
          globalThis.Promise = function () { throw Error('Global Promise called'); };
          Array.prototype.forEach = () => { throw Error('forEach called'); };
        `,
      },
      { preserveModules: true, minify },
    );
    expect(run('main', ['--import', './setup.mjs'])).toEqual([
      'a start',
      'b start',
      'a end',
      'b end',
      'target',
      'main 1',
    ]);
  },
);

test('an unrelated entry keeps concurrent preparation of siblings in one chunk', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as ns from './target.mjs'; console.log(ns.x);",
      'target.mjs': "import './a.mjs'; import defer * as b from './b.mjs'; export const x = 1;",
      'a.mjs': waitsForRelease,
      'b.mjs': "console.log('b start'); globalThis.release(); await 0; console.log('b end');",
      'unrelated.mjs': "console.log('unrelated');",
    },
    {},
    ['main', 'unrelated'],
  );
  expect(run()).toEqual(['a start', 'b start', 'a end', 'b end', '1']);
  expect(run('unrelated')).toEqual(['unrelated']);
});

test.each([
  ['separate', 'split'],
  ['separate', 'multi'],
  ['separate', 'preserve'],
  ['eager', 'split'],
  ['eager', 'preserve'],
  ['parent', 'split'],
  ['parent', 'preserve'],
  ['relay', 'split'],
  ['relay', 'preserve'],
])('independent imports start before the wait (%s, %s)', async (shape, layout) => {
  const parent = shape === 'parent' || shape === 'relay';
  const files = {
    'main.mjs': parent
      ? "import defer * as ns from './target.mjs'; console.log('main', ns.x);"
      : `${shape === 'eager' ? "import './a.mjs'" : "import defer * as a from './a.mjs'"}; import defer * as b from './b.mjs'; console.log('main', typeof b);`,
    'a.mjs': waitsForRelease,
    'b.mjs': "console.log('b start'); globalThis.release(); await 0; console.log('b end');",
    'use-a.mjs': "import './a.mjs';",
    'use-b.mjs': "import './b.mjs';",
    'target.mjs': `import './parent.mjs'; ${shape === 'relay' ? 'await 0;' : ''} export const x = 1;`,
    'parent.mjs': `import './a.mjs'; import './release.mjs'; ${shape === 'relay' ? '' : 'await 0;'} console.log('parent');`,
    'release.mjs': "console.log('release'); globalThis.release();",
  };
  const output: OutputOptions =
    layout === 'split'
      ? {
          codeSplitting: {
            groups: [
              { name: 'group-a', test: /[\\/]a\.mjs$/ },
              { name: 'group-b', test: /[\\/](b|release)\.mjs$/ },
            ],
          },
        }
      : { preserveModules: layout === 'preserve' };
  const run = await bundle(
    files,
    output,
    layout === 'multi' ? ['main', 'use-a', 'use-b'] : ['main'],
  );
  expect(run()).toEqual(
    parent
      ? ['a start', 'release', 'a end', 'parent', 'main 1']
      : ['a start', 'b start', 'a end', 'b end', 'main object'],
  );
});

test.each([false, true])(
  'a preserved async entry can start concurrently or load directly, strict %s',
  async (strictExecutionOrder) => {
    const run = await bundle(
      {
        'main.mjs':
          "import defer * as a from './a.mjs'; import './b.mjs'; console.log('main', a.x);",
        'a.mjs': `
          console.log('start');
          if (!globalThis.direct) await new Promise(r => globalThis.release = r);
          console.log('end');
          export const x = 1;
        `,
        'b.mjs': "console.log('release'); globalThis.release(); await 0;",
      },
      { preserveModules: true, strictExecutionOrder },
      ['main', 'a', 'b'],
    );
    const evaluate = (source: string) => run('main', ['--input-type=module', '-e', source]);
    expect(evaluate("await import('./out/main.mjs'); await import('./out/a.mjs');")).toEqual([
      'start',
      'release',
      'end',
      'main 1',
    ]);
    expect(
      evaluate("globalThis.direct = true; console.log((await import('./out/a.mjs')).x);"),
    ).toEqual(['start', 'end', '1']);
  },
);

test.each([{}, { minify: true }, { codeSplitting: false }, { preserveModules: true }])(
  'an eager async request retains its lexical scope while a later gather releases it, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs':
          "import './a.mjs'; import defer * as ns from './lazy.mjs'; console.log('main', typeof ns);",
        'a.mjs':
          "console.log('a', typeof arguments); await new Promise(r => globalThis.release = r); console.log('done');",
        'lazy.mjs': "import './release.mjs'; console.log('lazy');",
        'release.mjs': "console.log('release'); globalThis.release(); await 0;",
      },
      output,
    );
    expect(run()).toEqual(['a undefined', 'release', 'done', 'main object']);
  },
);

test.each([
  { first: '', last: '', winner: 'a' },
  { first: 'await 0;', last: 'await 0;', winner: 'a' },
  { first: 'await 0;', last: '', winner: 'b' },
])('a gather and eager sibling report the first rejection, %j', async ({ first, last, winner }) => {
  const run = await bundle({
    'main.mjs':
      "import defer * as ns from './group.mjs'; import './b.mjs'; console.log('unreachable');",
    'group.mjs': "import './a.mjs'; import './blocked.mjs'; console.log('unreachable');",
    'a.mjs': `console.log('a'); ${first} if (globalThis) throw 'a'; await 0;`,
    'blocked.mjs': "console.log('blocked'); await new Promise(() => {});",
    'b.mjs': `console.log('b'); ${last} if (globalThis) throw 'b'; await 0;`,
  });
  expect(
    run('main', [
      '--unhandled-rejections=strict',
      '--input-type=module',
      '-e',
      "await import('./out/main.mjs').catch(e => console.log('caught', e))",
    ]),
  ).toEqual(['a', 'blocked', 'b', `caught ${winner}`]);
});

test('an eager user sharing a group with a scheduled sibling stays in its own entry', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as p from './parent.mjs'; console.log('main', typeof p);",
      'parent.mjs': "import './a.mjs'; import './release.mjs'; await 0; console.log('parent');",
      'a.mjs': waitsForRelease,
      'release.mjs': "console.log('release'); globalThis.release();",
      'other.mjs': "console.log('other');",
    },
    { codeSplitting: { groups: [{ name: 'shared', test: /[\\/](release|other)\.mjs$/ }] } },
    ['main', 'other'],
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'parent', 'main object']);
  expect(run('other')).toEqual(['other']);
});

test('an earlier external dependency can still require native async scheduling', async () => {
  const run = await bundle(
    {
      'main.mjs':
        "import './a.mjs'; import defer * as b from './b.mjs'; console.log('main', typeof b);",
      'a.mjs': `import 'node:path'; ${waitsForRelease}`,
      'b.mjs': "console.log('release'); globalThis.release(); await 0;",
    },
    { preserveModules: true },
    ['main'],
    'would wait for them in sequence',
    undefined,
    ['node:path'],
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'main object']);
});

test.each([true, false])(
  'an earlier request already starts the async dependency, deferred %s',
  async (deferred) => {
    const run = await bundle(
      {
        'main.mjs': `${deferred ? "import defer * as first from './target.mjs'" : "import './async.mjs'"}; import defer * as ns from './target.mjs'; console.log(typeof ns);`,
        'target.mjs': "import './async.mjs'; console.log('target'); export const x = 1;",
        'async.mjs': "await 0; console.log('async');",
      },
      { preserveModules: true },
    );
    expect(run()).toEqual(['async', 'object']);
  },
);

test.each(['async', 'sync', 'relay'])(
  'a later eager import of %s shares the prepared dependency',
  async (target) => {
    const first = target === 'async' ? 'async' : 'relay';
    const run = await bundle(
      {
        'main.mjs': "import defer * as ns from './outer.mjs'; console.log('main', typeof ns);",
        'outer.mjs': "import './parent.mjs'; console.log('outer');",
        'parent.mjs': `import defer * as ns from './${first}.mjs'; import './${target}.mjs'; await 0; console.log('parent');`,
        'relay.mjs': "import './async.mjs'; console.log('relay');",
        'async.mjs': "import './sync.mjs'; await 0; console.log('async');",
        'sync.mjs': "console.log('sync');",
      },
      { preserveModules: true },
    );
    expect(run()).toEqual([
      'sync',
      'async',
      ...(target === 'relay' ? ['relay'] : []),
      'parent',
      'main object',
    ]);
  },
);

test('a sync dependency reached only during preparation still needs to start', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as ns from './parent.mjs'; console.log('main', typeof ns);",
      'parent.mjs':
        "import defer * as ns from './relay.mjs'; import './release.mjs'; await 0; console.log('parent');",
      'relay.mjs': "import './async.mjs'; import './release.mjs';",
      'async.mjs': waitsForRelease,
      'release.mjs': "console.log('release'); globalThis.release();",
    },
    { preserveModules: true },
  );
  expect(run()).toEqual(['a start', 'release', 'a end', 'parent', 'main object']);
});

test.each([false, true])(
  'repeated async prerequisite, independent dependency %s',
  async (release) => {
    const run = await bundle(
      {
        'main.mjs': "import defer * as ns from './outer.mjs'; console.log('main', typeof ns);",
        'outer.mjs': "import './parent.mjs'; console.log('outer');",
        'parent.mjs':
          "import defer * as ns from './relay.mjs'; import './nested.mjs'; await 0; console.log('parent');",
        'nested.mjs': `import defer * as ns from './relay.mjs'; ${release ? "import './release.mjs';" : ''} await 0; console.log('nested');`,
        'relay.mjs': "import './async.mjs'; console.log('relay');",
        'async.mjs': release ? waitsForRelease : "await 0; console.log('async');",
        'release.mjs': "console.log('release'); globalThis.release();",
      },
      { preserveModules: true },
    );
    expect(run()).toEqual(
      release
        ? ['a start', 'release', 'a end', 'nested', 'parent', 'main object']
        : ['async', 'nested', 'parent', 'main object'],
    );
  },
);

test('a sibling that waits for just one of two async dependencies can release the other', async () => {
  const run = await bundle(
    {
      'main.mjs': "import defer * as ns from './parent.mjs'; console.log('main', typeof ns);",
      'parent.mjs':
        "import defer * as ns from './both.mjs'; import './release.mjs'; await 0; console.log('parent');",
      'both.mjs': "import './blocked.mjs'; import './ready.mjs';",
      'blocked.mjs': waitsForRelease,
      'ready.mjs': "await 0; console.log('ready');",
      'release.mjs': "import './ready.mjs'; console.log('release'); globalThis.release();",
    },
    { preserveModules: true },
  );
  expect(run()).toEqual(['a start', 'ready', 'release', 'a end', 'parent', 'main object']);
});

test.each([
  { format: 'esm' },
  { format: 'cjs', strictExecutionOrder: true },
  { format: 'esm', preserveModules: true, minify: true },
  { format: 'cjs', preserveModules: true },
  { format: 'esm', codeSplitting: false },
  { format: 'cjs', codeSplitting: false, minify: true },
] satisfies OutputOptions[])(
  'a dynamic CommonJS target is lazy until a read or eager import, %j',
  async (output) => {
    const run = await bundle(
      {
        'main.mjs': `async function test() {
      const a = await import.defer('./target.cjs');
      const b = await import.defer('./target.cjs');
      console.log('loaded', a === b, a.then, Object.prototype.toString.call(a));
      if (!globalThis.eager) console.log('deferred', a.default.value);
      const ordinary = await import('./target.cjs');
      console.log('eager', ordinary.default.value, ordinary.default === b.default);
    }
    test();`,
        'target.cjs': "console.log('factory'); module.exports = { value: 42 };",
      },
      output,
    );
    const ready = 'loaded true undefined [object Deferred Module]';
    expect(run()).toEqual([ready, 'factory', 'deferred 42', 'eager 42 true']);
    expect(run('main', ['--import', 'data:text/javascript,globalThis.eager=true'])).toEqual([
      ready,
      'factory',
      'eager 42 true',
    ]);
    const main = run.chunks.find((chunk) => chunk.fileName.startsWith('main.'))!;
    expect(main.dynamicImports).toHaveLength(
      output.codeSplitting === false
        ? 0
        : output.preserveModules && output.format === 'esm'
          ? 2
          : 1,
    );
  },
);

test.each(['esm', 'cjs'] as const)(
  'static and dynamic readers share a deferred CommonJS namespace across files, %s',
  async (format) => {
    const run = await bundle(
      {
        'main.mjs': `async function test() {
      const ns = await import.defer('./target.cjs');
      const other = await import('./other.mjs');
      console.log('same', other.ns === ns, 'then' in ns);
      console.log('receiver', other.call() === ns, ns.self() === ns);
      console.log('value', ns.value, other.ns.default.value);
    }
    test();`,
        'other.mjs': `import defer * as ns from './target.cjs';
      export { ns };
      export const call = () => ns.self();`,
        'target.cjs': `console.log('factory');
      exports.then = () => { throw Error('assimilated'); };
      exports.self = function () { return this; };
      exports.value = 1;`,
      },
      { format },
    );
    expect(run()).toEqual(['same true false', 'factory', 'receiver true true', 'value 1 1']);
  },
);

test('import.defer() resolves before a throwing CommonJS factory runs', async () => {
  const run = await bundle({
    'main.mjs': `globalThis.failure = {};
      const ns = await import.defer('./target.cjs');
      console.log('loaded');
      for (const target of [ns, await import.defer('./target.cjs')]) {
        try { console.log(target.default); }
        catch (error) { console.log('caught', error === globalThis.failure); }
      }`,
    'target.cjs': "console.log('factory'); throw globalThis.failure;",
  });
  expect(run()).toEqual(['loaded', 'factory', 'caught true', 'caught true']);
});

test.each(['then', 'other'])('dynamic imports of a target exporting %s', async (name) => {
  const sources: Record<string, string> = {
    'main.mjs':
      "export const load = () => import.defer('target.mjs'); export const eager = () => import('target.mjs'); export const extra = () => import('extra.mjs');",
    'second.mjs': "export const load = () => import.defer('target.mjs');",
    'extra.mjs': 'export const extraValue = 1;',
    'target.mjs': `export function ${name}() {}`,
  };
  const build = await rolldown({
    input: ['main.mjs', 'second.mjs'],
    experimental: { importDefer: true },
    plugins: [
      {
        name: 'sources',
        resolveId: (id) => (id in sources ? id : null),
        load: (id) => sources[id],
      },
    ],
  });
  try {
    const { output } = await build.generate({});
    const chunks = output.filter((item) => item.type === 'chunk');
    const entries = chunks.filter((chunk) => chunk.isEntry);
    const target = chunks.find((chunk) => chunk.exports.includes(name))!;
    const main = entries.find((entry) => entry.exports.includes('eager'))!;
    const second = entries.find((entry) => entry !== main)!;
    const destination = chunks.find((chunk) => chunk.fileName === second.dynamicImports[0])!;
    const extra = chunks.find((chunk) => chunk.exports.includes('extraValue'))!;
    expect(second.dynamicImports).toEqual([destination.fileName]);
    expect(main.dynamicImports).toEqual([destination.fileName, extra.fileName]);
    for (const entry of entries) expect(entry.code).toContain(`./${destination.fileName}`);
    if (name === 'then') {
      expect(chunks).toHaveLength(5);
      expect(destination.imports).toEqual([target.fileName]);
      expect(destination.exports).not.toContain('then');
    } else {
      expect(chunks).toHaveLength(4);
      expect(destination).toBe(target);
    }
  } finally {
    await build.close();
  }
});

test.each([false, true])(
  'profilerNames preserves the deferred body name, minify %s',
  async (minify) => {
    const run = await bundle(
      {
        'main.mjs': "import defer * as ns from './target.mjs'; console.log(ns.frame);",
        'target.mjs': "import { caller } from './stack.mjs'; export const frame = caller();",
        'stack.mjs': `export function caller() {
        const previous = Error.prepareStackTrace;
        try {
          Error.prepareStackTrace = (_, frames) => frames[1].getFunctionName();
          return new Error().stack;
        } finally { Error.prepareStackTrace = previous; }
      }`,
      },
      { generatedCode: { profilerNames: true }, minify },
    );
    expect(run().map((name) => path.basename(name))).toEqual(['target.mjs']);
  },
);

const countMatches = (code: string, pattern: RegExp) => (code.match(pattern) ?? []).length;

test.each([{}, { format: 'cjs' }, { strictExecutionOrder: true }] satisfies OutputOptions[])(
  'completed deferred barrel via named re-export, %j',
  async (output) => {
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'lib/barrel.mjs': "import defer * as reader from '../reader.mjs'; export { reader };",
        'reader.mjs':
          "globalThis.observed = globalThis.readTarget(); export const value = 'reader';",
        'target.mjs': "import './lib/barrel.mjs'; export const value = 'target';",
        'runner.mjs':
          "export { reader } from './lib/barrel.mjs'; import './reader.mjs'; export const value = 'runner';",
        'main.mjs': `import defer * as target from './target.mjs';
          import defer * as runner from './runner.mjs';
          globalThis.readTarget = () => target.value;
          console.log(runner.value, globalThis.observed);`,
      },
      output,
    );
    expect(run()).toEqual(['runner target']);
  },
);

test.each([
  {},
  { format: 'cjs' },
  { preserveModules: true },
  { preserveModules: true, format: 'cjs' },
  { strictExecutionOrder: true },
] satisfies OutputOptions[])(
  'contracted readiness symbol is linked across chunks when only kept for side effects, %j',
  async (output) => {
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'lib/b.mjs': "export { c } from '../c.mjs';",
        'lib/d.mjs': "export { d } from '../c.mjs';",
        'd.mjs': "export const d = 'D';",
        'c.mjs': "export { d } from './d.mjs'; export const c = 'C'; globalThis.cRan = 1;",
        'a.mjs': "import { c } from './lib/b.mjs'; console.log('a');",
        't.mjs': "import './a.mjs'; export const value = 'T';",
        'other.mjs': "import { d } from './lib/d.mjs'; export { d };",
        'main.mjs': `import defer * as t from './t.mjs';
          import { d } from './lib/d.mjs';
          console.log('main', d, t.value);`,
      },
      output,
      ['main', 'other'],
    );
    expect(run()).toEqual(['a', 'main D T']);
  },
);

test.each([
  {},
  { format: 'cjs' },
  { strictExecutionOrder: true },
  { codeSplitting: { groups: [{ name: 'leaf', test: /[\\/]f\.mjs$/ }] } },
] satisfies OutputOptions[])(
  'multi-chunk re-export dominator stays live without reverse chunk dependency, %j',
  async (output) => {
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'lib/b.mjs': "export { g } from '../f.mjs';",
        'g.mjs': "export const g = 'G';",
        'f.mjs': "export { g } from './g.mjs'; console.log('f reads', globalThis.readT2());",
        't1.mjs': "export { g } from './lib/b.mjs'; export const value = 't1';",
        't2.mjs': "export { g } from './lib/b.mjs'; export const value = 't2';",
        'setup.mjs': `import defer * as t2 from './t2.mjs';
          globalThis.readT2 = () => { try { return t2.value; } catch (e) { return e.name; } };`,
        'main.mjs': `import './setup.mjs';
          import defer * as t1 from './t1.mjs';
          console.log('main', t1.value);`,
      },
      output,
    );
    expect(run()).toEqual(['f reads TypeError', 'main t1']);
    if (output.codeSplitting) {
      const leaf = run.chunks.find((chunk) => chunk.fileName.startsWith('leaf-'));
      expect(leaf).toBeDefined();
      expect(leaf!.code).not.toContain('init_b');
      expect(leaf!.imports.every((file) => !file.startsWith('main'))).toBe(true);
    }
  },
);

test.each([{}, { format: 'cjs' }, { strictExecutionOrder: true }] satisfies OutputOptions[])(
  'removed tracked barrel forwards 1-hop and 2-hop cross-chunk eager init without bleeding, %j',
  async (output) => {
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'lib/b.mjs':
          "export { x } from '../x.mjs'; export { f1 } from '../f1.mjs'; export { g } from './b2.mjs';",
        'lib/b2.mjs': "export { g } from '../f2.mjs';",
        'lib/alt.mjs': "export { g } from '../f2.mjs';",
        'x.mjs': "export const x = 'X';",
        'g.mjs': "export const g = 'G';",
        'marker.mjs': "console.log('marker');",
        'f1.mjs': "console.log('f1'); export const f1 = 'F1';",
        'f2.mjs': "export { g } from './g.mjs'; console.log('f2');",
        't1.mjs':
          "export { g as g2 } from './lib/alt.mjs'; import './marker.mjs'; export { f1, g } from './lib/b.mjs'; export const value = 't1';",
        't2.mjs': "import './x.mjs'; export const value = 't2';",
        'entry2.mjs': "import './f1.mjs'; export const e2 = 1;",
        'main.mjs': `import defer * as t1 from './t1.mjs';
          import defer * as t2 from './t2.mjs';
          console.log('main', t1.value);
          export const readT2 = () => t2.value;`,
      },
      { ...output, codeSplitting: { groups: [{ name: 'leaf', test: /[\\/]f2\.mjs$/ }] } },
      ['main', 'entry2'],
    );
    expect(run()).toEqual(['marker', 'f1', 'f2', 'main t1']);
    const main = run.chunks.find((chunk) => chunk.fileName.startsWith('main.'))!;
    expect(main.code).not.toContain('function init_f1');
    expect(main.code).not.toContain('function init_f2');
    expect(run.chunks.some((chunk) => chunk.fileName.startsWith('leaf-'))).toBe(true);
  },
);

test.each([
  {},
  { strictExecutionOrder: true },
  { preserveModules: true },
] satisfies OutputOptions[])(
  'async shared eager initializer and independent readiness list, %j',
  async (output) => {
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'lib/b.mjs': [0, 1, 2, 3].map((i) => `export { f${i} } from '../f${i}.mjs';`).join('\n'),
        ...Object.fromEntries(
          [0, 1, 2, 3].map((i) => [
            `f${i}.mjs`,
            `${i === 0 ? 'await Promise.resolve(); ' : ''}(globalThis.effects ??= []).push('f${i}');${i === 1 ? ' globalThis.onLeaf?.();' : ''} export const f${i} = ${i};`,
          ]),
        ),
        ...Object.fromEntries(
          [0, 1, 2, 3, 4].map((i) => [
            `t${i}.mjs`,
            `export { f0 } from './lib/b.mjs'; export const value = ${i};`,
          ]),
        ),
        'other.mjs': [0, 1, 2, 3].map((i) => `import './f${i}.mjs';`).join('\n'),
        'main.mjs': `${[0, 1, 2, 3, 4].map((i) => `import defer * as t${i} from './t${i}.mjs';`).join('\n')}
          const readers = [${[0, 1, 2, 3, 4].map((i) => `() => t${i}.value`).join(', ')}];
          console.log('before', JSON.stringify(globalThis.effects ?? []));
          let reentry = null;
          globalThis.onLeaf = () => { try { readers[1](); } catch (e) { reentry = e.name; } };
          console.log('first', readers[0](), reentry, JSON.stringify(globalThis.effects));
          console.log('all', JSON.stringify(readers.map((r) => r())), JSON.stringify(globalThis.effects));`,
      },
      output,
      ['main', 'other'],
    );
    expect(run()).toEqual([
      'before ["f0"]',
      'first 0 TypeError ["f0","f1","f2","f3"]',
      'all [0,1,2,3,4] ["f0","f1","f2","f3"]',
    ]);
    const leafCalls = /(?<!function )\binit_f[0-3]\(/g;
    const eagerCalls = /(?<!function )\beager_b\(/g;
    if (output.preserveModules) {
      const barrel = run.chunks.find((chunk) => chunk.fileName.endsWith('lib/b.mjs'))!;
      expect(countMatches(barrel.code, leafCalls)).toBe(5);
      for (let i = 0; i < 5; i += 1) {
        const target = run.chunks.find((chunk) => chunk.fileName.endsWith(`t${i}.mjs`))!;
        expect(countMatches(target.code, leafCalls)).toBe(0);
        expect(countMatches(target.code, eagerCalls)).toBe(2);
      }
    } else {
      const main = run.chunks.find((chunk) => chunk.fileName.startsWith('main.'))!;
      expect(countMatches(main.code, leafCalls)).toBe(5);
      expect(countMatches(main.code, eagerCalls)).toBe(10);
    }
    const depsChunk = run.chunks.find((chunk) => chunk.code.includes('function deps_b'))!;
    const depsBody = depsChunk.code.match(/function deps_b\(\)[\s\S]*?\n\}/)?.[0] ?? '';
    expect(depsBody).toContain('eager_b');
  },
);

const baseCycleVariants: OutputOptions[] = [{}, { format: 'cjs' }, { preserveModules: true }];

test.each([
  ...([1, 5, 9] as const).flatMap((n) => baseCycleVariants.map((o) => [n, o] as const)),
  [1, { codeSplitting: { groups: [{ name: 'leaves', test: /[\\/]f[0-2]\.mjs$/ }] } }],
  [5, { codeSplitting: { groups: [{ name: 'shared', test: /[\\/]lib[\\/][bc]\.mjs$/ }] } }],
  [5, { codeSplitting: { groups: [{ name: 'leaves', test: /[\\/]f[0-2]\.mjs$/ }] } }],
  [9, { strictExecutionOrder: true }],
] as [number, OutputOptions][])(
  'removed tracked barrel cycle preserves leaf order and atomic SCC selection, %i targets, %j',
  async (count, output) => {
    const entryBarrel = count === 1 ? './lib/c.mjs' : './lib/a.mjs';
    const indices = Array.from({ length: count }, (_, i) => i);
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        ...(count > 1 ? { 'lib/a.mjs': "export { f0 } from './c.mjs';" } : {}),
        'lib/b.mjs':
          "export { f2 } from './c.mjs'; export { f0 } from '../f0.mjs'; export { f1 } from '../f1.mjs';",
        'lib/c.mjs': "export { f0 } from './b.mjs'; export { f2 } from '../f2.mjs';",
        ...Object.fromEntries(
          [0, 1, 2].map((i) => [
            `f${i}.mjs`,
            `(globalThis.effects ??= []).push(${i}); export const f${i} = ${i};`,
          ]),
        ),
        ...Object.fromEntries(
          indices.map((i) => [
            `t${i}.mjs`,
            `export { f0 } from '${entryBarrel}'; export const value = ${i};`,
          ]),
        ),
        'other.mjs': "import './f0.mjs'; import './f1.mjs'; import './f2.mjs';",
        'main.mjs': `${indices.map((i) => `import defer * as t${i} from './t${i}.mjs';`).join('\n')}
          const readers = [${indices.map((i) => `() => t${i}.value`).join(', ')}];
          console.log('before', JSON.stringify(globalThis.effects ?? []));
          console.log('first', readers[0](), JSON.stringify(globalThis.effects));
          console.log('all', JSON.stringify(readers.map((r) => r())), JSON.stringify(globalThis.effects));`,
      },
      output,
      ['main', 'other'],
    );
    expect(run()).toEqual([
      'before []',
      'first 0 [0,1,2]',
      `all ${JSON.stringify(indices)} [0,1,2]`,
    ]);
    const leafCalls = /(?<!function )\binit_f[0-2]\(/g;
    const eagerB = /(?<!function )\beager_b\(/g;
    const eagerC = /(?<!function )\beager_c\(/g;
    if (count === 5) {
      for (const chunk of run.chunks) {
        expect(chunk.code).not.toContain('function eager_b');
        expect(chunk.code).not.toContain('function eager_c');
      }
    } else if (count === 9) {
      if (output.preserveModules) {
        const b = run.chunks.find((chunk) => chunk.fileName.endsWith('lib/b.mjs'))!;
        const c = run.chunks.find((chunk) => chunk.fileName.endsWith('lib/c.mjs'))!;
        expect(countMatches(b.code, leafCalls)).toBe(2);
        expect(countMatches(b.code, eagerC)).toBe(1);
        expect(countMatches(c.code, leafCalls)).toBe(1);
        expect(countMatches(c.code, eagerB)).toBe(1);
      } else {
        const main = run.chunks.find((chunk) => chunk.fileName.startsWith('main.'))!;
        expect(countMatches(main.code, leafCalls)).toBe(3);
        expect(countMatches(main.code, eagerB)).toBe(1);
        expect(countMatches(main.code, eagerC)).toBe(10);
      }
    }
  },
);

const nestedAsyncVariants: OutputOptions[] = [
  {},
  { codeSplitting: false },
  { strictExecutionOrder: true },
  { codeSplitting: false, strictExecutionOrder: true },
];

test.each(
  (['prepare', 'defer'] as const).flatMap((mode) =>
    nestedAsyncVariants.map((o) => [mode, o] as const),
  ),
)(
  'nested async shared eager initializer stays visible to %s readiness walks, %j',
  async (mode, output) => {
    const isPrepare = mode === 'prepare';
    const barrel = isPrepare ? './lib/d.mjs' : './lib/c.mjs';
    const leafNames = [
      'f0',
      'f1',
      'f2',
      'f3',
      'g0',
      'g1',
      'g2',
      ...(isPrepare ? ['h0', 'h1', 'h2'] : []),
    ];
    const reexports = isPrepare
      ? ['h0', 'h1', 'h2', 'g0', 'f0', 'f0']
      : ['g0', 'g1', 'g2', 'f0', 'f0', 'f0'];
    const runnerTargets = isPrepare ? [0, 1, 2, 3, 4] : [0, 1, 2, 3, 4, 5];
    const run = await bundle(
      {
        'lib/package.json': '{"sideEffects":false}',
        'gate.mjs':
          'let resolve, waiting, started; export const promise = new Promise((r) => { resolve = r; }); export const open = () => resolve(); export const f3Waiting = new Promise((r) => { waiting = r; }); export const markF3Waiting = () => waiting(); export const secondStarted = new Promise((r) => { started = r; }); export const markSecondStarted = () => started(); export const log = [];',
        'second.mjs': "import { markSecondStarted } from './gate.mjs'; markSecondStarted();",
        'before_t0.mjs': "import { log } from './gate.mjs'; log.push('before_t0');",
        'lib/b.mjs': [0, 1, 2, 3].map((i) => `export { f${i} } from '../f${i}.mjs';`).join('\n'),
        'lib/c.mjs': `${[0, 1, 2].map((i) => `export { g${i} } from '../g${i}.mjs';`).join('\n')}\nexport { ${isPrepare ? 'f0, f1, f2, f3' : 'f0'} } from './b.mjs';`,
        ...(isPrepare
          ? {
              'lib/d.mjs': `${[0, 1, 2].map((i) => `export { h${i} } from '../h${i}.mjs';`).join('\n')}\nexport { g0, g1, g2, f0, f1, f2, f3 } from './c.mjs';`,
              'holder.mjs':
                "import defer * as t5 from './t5.mjs'; export const readT5 = () => t5.v;",
            }
          : {}),
        ...Object.fromEntries(
          leafNames.map((name) => [
            `${name}.mjs`,
            name === 'f3'
              ? "import { promise, log, markF3Waiting } from './gate.mjs'; markF3Waiting(); await promise; log.push('f3'); export const f3 = 3;"
              : `import { log } from './gate.mjs'; log.push('${name}'); export const ${name} = ${name[1]};`,
          ]),
        ),
        ...Object.fromEntries(
          reexports.map((sym, i) => [
            `t${i}.mjs`,
            i === 0
              ? `import './before_t0.mjs'; export { ${sym} } from '${barrel}'; import { log } from './gate.mjs'; log.push('t0-body'); export const v = 0;`
              : `export { ${sym} } from '${barrel}'; export const v = ${i};`,
          ]),
        ),
        'other.mjs': leafNames.map((name) => `import './${name}.mjs';`).join('\n'),
        'trigger.mjs': `${isPrepare ? '' : "import './second.mjs'; "}import { v } from './t5.mjs'; import { log } from './gate.mjs'; log.push('trigger:' + v); export { v };`,
        'runner.mjs': `import { log } from './gate.mjs';
          ${isPrepare ? "import './second.mjs';" : ''}
          ${runnerTargets.map((i) => `import defer * as t${i} from './t${i}.mjs';`).join('\n')}
          log.push('runner-body');
          try { log.push('in-runner:t0=' + t0.v); } catch (e) { log.push('in-runner:ERR:' + e.name + ':' + e.message); }
          export const readRest = () => [${runnerTargets
            .slice(1)
            .map((i) => `t${i}.v`)
            .join(', ')}];`,
        'main.mjs': `import { open, log, f3Waiting, secondStarted } from './gate.mjs';
          export const keep = () => ${isPrepare ? "[import('./holder.mjs'), import('./other.mjs')]" : "import('./other.mjs')"};
          const ${isPrepare ? "pTrig = import('./trigger.mjs')" : "pRunner = import('./runner.mjs')"};
          await f3Waiting;
          const ${isPrepare ? "pRunner = import('./runner.mjs')" : "pTrig = import('./trigger.mjs')"};
          await secondStarted;
          open();
          const [r] = await Promise.all([pRunner, pTrig]);
          await new Promise((r) => setTimeout(r, 10));
          console.log(JSON.stringify({ rest: r.readRest(), log }));`,
      },
      output,
    );
    expect(JSON.parse(run().join('\n'))).toEqual(
      isPrepare
        ? {
            rest: [1, 2, 3, 4],
            log: [
              'h0',
              'h1',
              'h2',
              'g0',
              'g1',
              'g2',
              'f0',
              'f1',
              'f2',
              'f3',
              'trigger:5',
              'runner-body',
              'before_t0',
              't0-body',
              'in-runner:t0=0',
            ],
          }
        : {
            rest: [1, 2, 3, 4, 5],
            log: [
              'g0',
              'g1',
              'g2',
              'f0',
              'f1',
              'f2',
              'f3',
              'runner-body',
              'in-runner:ERR:TypeError:A deferred module or a module that it imports is evaluating',
              'trigger:5',
            ],
          },
    );
  },
);

test.each([{}, { preserveModules: true }, { strictExecutionOrder: true }])(
  'all entries request an external before a deferred module imports it, %j',
  async (output) => {
    const prefix = "import 'before'; import 'ext'; import defer * as ns from './lazy.mjs';";
    const run = await bundle(
      {
        'node_modules/before/package.json': '{"name":"before","main":"index.mjs"}',
        'node_modules/before/index.mjs': "console.log('before');",
        'node_modules/ext/package.json': '{"name":"ext","main":"index.mjs"}',
        'node_modules/ext/index.mjs':
          "console.log('start'); await 0; console.log('ready'); export const value = 1;",
        'main.mjs': `${prefix} console.log('main'); console.log(ns.value);`,
        'idle.mjs': `${prefix} console.log('idle', typeof ns);`,
        'lazy.mjs': "export { value } from 'ext'; console.log('lazy');",
      },
      output,
      ['main', 'idle'],
      false,
      undefined,
      ['before', 'ext'],
    );
    expect(run()).toEqual(['before', 'start', 'ready', 'main', 'lazy', '1']);
    expect(run('idle')).toEqual(['before', 'start', 'ready', 'idle object']);
  },
);

test('a deferred named re-export initializes its external across preserved files', async () => {
  const run = await bundle(
    {
      'package.json': '{"sideEffects":false}',
      'main.mjs': "import defer * as ns from './a.mjs'; console.log(ns.token);",
      'a.mjs': "export { token } from './b.mjs';",
      'b.mjs': "export { token } from './c.mjs';",
      'c.mjs': "export { sep as token } from 'node:path';",
    },
    { format: 'cjs', preserveModules: true },
  );
  expect(run()).toEqual([path.sep]);
});

test.each([
  { format: 'cjs', preserveModules: true },
  { format: 'cjs', preserveModules: false },
] satisfies OutputOptions[])(
  'a deferred re-exported external evaluates once on first read, %j',
  async (output) => {
    const run = await bundle(
      {
        'package.json': '{"sideEffects":false}',
        'node_modules/ext/package.json': '{"name":"ext","main":"index.cjs"}',
        'node_modules/ext/index.cjs': "console.log('ext evaluated'); exports.token = 'ext';",
        'main.mjs': `import defer * as ns from './a.mjs';
          console.log('before');
          console.log('read', ns.token);
          console.log('again', ns.token);`,
        'idle.mjs': "import defer * as ns from './a.mjs'; console.log('loaded', typeof ns);",
        'a.mjs': "export { token } from './b.mjs';",
        'b.mjs': "export { token } from './c.mjs';",
        'c.mjs': "export { token } from 'ext';",
      },
      output,
      ['main', 'idle'],
      false,
      undefined,
      ['ext'],
    );
    expect(run('idle')).toEqual(['loaded object']);
    expect(run('main')).toEqual(['before', 'ext evaluated', 'read ext', 'again ext']);
  },
);

test.each([false, true])(
  'a cyclic external method call has the deferred namespace as its receiver, strict %s',
  async (strictExecutionOrder) => {
    const run = await bundle(
      {
        'node_modules/ext/index.js':
          "console.log('ext'); exports.self = function () { return this; };",
        'main.mjs': `import './reader.mjs';
          import defer * as ns from 'ext';
          export function call() { return ns.self(); }
          console.log('main', globalThis.early === ns);`,
        'reader.mjs': `import { call } from './main.mjs';
          console.log('reader');
          globalThis.early = call();`,
      },
      { format: 'cjs', strictExecutionOrder },
      ['main'],
      false,
      undefined,
      ['ext'],
    );
    expect(run()).toEqual(['reader', 'ext', 'main true']);
  },
);

test('a deferred re-exported external initializes across split CJS chunks', async () => {
  const run = await bundle(
    {
      'package.json': '{"sideEffects":false}',
      'node_modules/ext/package.json': '{"name":"ext","main":"index.cjs"}',
      'node_modules/ext/index.cjs': "console.log('ext evaluated'); exports.token = 'ext';",
      'main.mjs': `import defer * as ns from './a.mjs';
        console.log('before');
        console.log('read', ns.token, ns.bVal());
        console.log('again', ns.token);`,
      'a.mjs': "export { token, bVal } from './b.mjs';",
      'b.mjs': "export { token } from './c.mjs'; export const bVal = () => 'b';",
      'c.mjs': "export { token } from 'ext';",
    },
    {
      format: 'cjs',
      codeSplitting: { groups: [{ name: 'c-chunk', test: /[\\/]c\.mjs$/ }] },
    },
    ['main'],
    false,
    undefined,
    ['ext'],
  );
  expect(run()).toEqual(['before', 'ext evaluated', 'read ext b', 'again ext']);
});

test('a re-exported deferred external namespace initializes across preserved CJS files', async () => {
  const run = await bundle(
    {
      'package.json': '{"sideEffects":false}',
      'node_modules/ext/package.json': '{"name":"ext","main":"index.cjs"}',
      'node_modules/ext/index.cjs': "console.log('ext evaluated'); exports.token = 'ext';",
      'main.mjs': `import defer * as ns from './a.mjs';
        console.log('before');
        const ext = ns.ext;
        console.log('got ext');
        console.log('read', ext.token);`,
      'a.mjs': "export { ext } from './b.mjs';",
      'b.mjs': "export { ext } from './c.mjs';",
      'c.mjs': "import defer * as ext from 'ext'; export { ext };",
    },
    { format: 'cjs', preserveModules: true },
    ['main'],
    false,
    undefined,
    ['ext'],
  );
  expect(run()).toEqual(['before', 'got ext', 'ext evaluated', 'read ext']);
});
