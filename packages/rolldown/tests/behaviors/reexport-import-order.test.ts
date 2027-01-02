import { expect, test } from 'vitest';
import { buildCase, runRoot, type Modules } from '../src/inline-common-chunks/harness';

// #12616. Only edge is marked side-effect-free. Reading the same value directly
// from other must not make the unused path through db live.
test.each([
  { name: 'unused', code: "import { other } from 'edge';", logs: [] },
  {
    name: 'dead-reader',
    code: "import { other } from 'edge'; export function server() { return other }",
    logs: [],
  },
  {
    name: 'dead-member',
    code: "import * as ns from 'edge'; export function server() { return ns.other }",
    logs: [],
  },
  {
    name: 'direct-read',
    code: "import { other } from 'edge'; import { other as x } from 'other'; __log(x);",
    logs: ['1:number'],
  },
  {
    name: 'live',
    code: "import { other } from 'edge'; __log(other);",
    logs: ['db:string', '1:number'],
  },
])('re-export side effects through a pure barrel ($name)', async ({ name, code, logs }) => {
  const built = await buildCase(`reexport-effects-${name}`, 'off', {
    input: { main: 'main' },
    inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' } },
    output: { strictExecutionOrder: false },
    modules: {
      main: "import { client } from 'shared'; client();",
      shared: `${code} export function client() { __log('entry') }`,
      edge: "export { other } from 'db';",
      db: "__log('db'); export { other } from 'other';",
      other: 'export const other = 1;',
    },
  });
  expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs: [...logs, 'entry:string'] });
});

test.each([
  {
    name: 'unused',
    entry: "__log('entry');",
    logs: ['entry:string', 'db:string', 'lazy:string 1:number'],
  },
  {
    name: 'used',
    entry: "__log('entry', other);",
    logs: ['db:string', 'entry:string 1:number', 'lazy:string 1:number'],
  },
  // A separate import of db can put it in a shared chunk. The inlined value
  // alone won't load that chunk, so check that db still runs before lazy.
  {
    name: 'db as a dynamic entry',
    entry: "import 'other'; if (globalThis.loadDb) import('db');",
    logs: ['db:string', 'lazy:string 1:number'],
  },
  {
    name: 'db imported by a second entry',
    entry: "import 'other'; if (globalThis.loadDb) import('second');",
    logs: ['db:string', 'lazy:string 1:number'],
  },
])('loads the re-export before its first reader ($name)', async ({ name, entry, logs }) => {
  const built = await buildCase(`reexport-lazy-${name}`, 'off', {
    input: { main: 'main' },
    inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' } },
    output: { strictExecutionOrder: false },
    modules: {
      main: `import { other } from 'edge'; ${entry} globalThis.__chain = import('lazy');`,
      lazy: "import { other } from 'edge'; __log('lazy', other);",
      second: "import 'db'; __log('second');",
      edge: "export { other } from 'db';",
      db: "__log('db'); export { other } from 'other';",
      other: 'export const other = 1;',
    },
  });
  expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs });
});

// A star exposes bridge's binding without creating a new import binding in the reader.
test.each([
  ['entry', "export * from 'bridge';"],
  ['dynamic', "export const n = (await import('api')).n;"],
  ['namespace', "import * as ns from 'api'; export const n = Object.values(ns)[0];"],
])('keeps initialization through a live star re-export (%s)', async (name, main) => {
  const built = await buildCase(`reexport-star-effects-${name}`, 'off', {
    input: { main: 'main' },
    inputOptions: {
      preserveEntrySignatures: 'strict',
      treeshake: { moduleSideEffects: (id) => id !== 'edge' },
    },
    output: { strictExecutionOrder: false },
    modules: {
      main,
      api: "export * from 'bridge';",
      bridge: "export { n } from 'edge'; __log(globalThis.ready);",
      edge: "export { n } from 'db';",
      db: "globalThis.ready = 1; export { n } from 'leaf';",
      leaf: 'export const n = 42;',
    },
  });
  expect(runRoot(built, 'main.js')).toMatchObject({
    error: null,
    logs: ['1:number'],
    exports: { n: '42:number' },
  });
});

// Flattening stars can leave db out of n's symbol chain. The default re-export
// keeps db reachable, but it should run only for a read through edge.
const readStar = "const { n } = await import('api'); __log(n());";
const fromDb = "export { default, n } from 'db';";
const fromLeaf = "export { default, n } from 'leaf';";
const starFromLeaf = "export { default } from 'leaf'; export * from 'leaf';";
test.each([
  ['dynamic', readStar, fromDb, fromLeaf, '1:number'],
  [
    'direct',
    "const { client } = await import('api'); __log(client());",
    fromDb,
    fromLeaf,
    'undefined',
  ],
  ['named', "import unused, { n } from 'edge'; __log(n());", fromDb, starFromLeaf, '1:number'],
  [
    'namespace',
    "import unused, * as ns from 'edge'; __log(ns.n());",
    fromDb,
    starFromLeaf,
    '1:number',
  ],
  ['stars', readStar, "export { default } from 'db'; export * from 'db';", fromLeaf, '1:number'],
])(
  'initializes a skipped star re-export only when used (%s)',
  async (name, main, edge, db, expected) => {
    const built = await buildCase(`reexport-skipped-star-${name}`, 'off', {
      input: { main: 'main' },
      inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' } },
      output: { strictExecutionOrder: false },
      modules: {
        main,
        api: "export { default } from 'edge'; export * from 'edge'; export { n as client } from 'leaf';",
        edge,
        db: `globalThis.ready = 1; ${db}`,
        leaf: 'export default 4; export function n() { return globalThis.ready }',
      },
    });
    expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs: [expected] });
  },
);

// Both barrels in the cycle list the other one first. A live read must still reach db.
const cyclicStars = "export * from 'relay'; export * from 'db.ts';";
test.each([
  ['cycle', "import { n } from 'edge'; __log(n());", cyclicStars, '1:number'],
  [
    'direct',
    "import { n as dead } from 'edge'; import { n } from 'leaf'; __log(n());",
    cyclicStars,
    'undefined',
  ],
  [
    'recursive-namespace',
    "import * as x from 'edge'; __log(x.ns.ns.n());",
    "export { n } from 'db.ts'; export * as ns from 'edge';",
    '1:number',
  ],
  [
    'inlined-enum',
    "import { n, Mode } from 'edge'; __log(Mode.On, globalThis.ready);",
    "export { n, Mode } from 'db.ts';",
    '42:number 1:number',
  ],
  [
    'missing-member',
    "import { n, ns } from 'edge'; __log(ns.missing, globalThis.ready);",
    "export * as ns from 'db.ts'; export { n } from 'db.ts';",
    'undefined 1:number',
  ],
])(
  'preserves initialization along the consumed re-export (%s)',
  async (name, main, edge, expected) => {
    const built = await buildCase(`reexport-initialization-${name}`, 'off', {
      input: { main: 'main' },
      inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' && id !== 'relay' } },
      output: { strictExecutionOrder: false },
      modules: {
        main,
        edge,
        relay: "export * from 'edge'; export * from 'db.ts';",
        'db.ts': "globalThis.ready = 1; export { n } from 'leaf'; export enum Mode { On = 42 }",
        leaf: 'export function n() { return globalThis.ready }',
      },
    });
    expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs: [expected] });
  },
);

// The named import makes db reachable. Only the namespace read uses a binding.
test.each([
  ['edge', '1:number'],
  ['leaf', 'undefined'],
])('tracks live re-exports across files (%s)', async (source, expected) => {
  const built = await buildCase(`reexport-across-files-${source}`, 'off', {
    input: { main: 'main' },
    inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' } },
    output: { strictExecutionOrder: false },
    modules: {
      main: "import { n } from 'edge'; import { client } from 'shared'; __log(client());",
      shared: `import * as ns from '${source}'; export function client() { return ns.n() }`,
      edge: "export * from 'db';",
      db: "globalThis.ready = 1; export { n } from 'leaf';",
      leaf: 'export function n() { return globalThis.ready }',
    },
  });
  expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs: [expected] });
});

// The first import supplies ui when the conditional assignment does not run.
test.each([
  ['redeclared', 'var'],
  ['assigned', ''],
])('keeps initialization of a conditional namespace (%s)', async (name, declaration) => {
  const built = await buildCase(`reexport-conditional-${name}`, 'off', {
    input: { main: 'main' },
    inputOptions: { treeshake: { moduleSideEffects: (id) => id !== 'edge' } },
    output: { strictExecutionOrder: false },
    modules: {
      main: "import { run } from 'shared'; __log(await run());",
      shared: `export function server() { return import('ui') }
        export async function run() {
          var ui = await import('ui')
          if (globalThis.cond) { ${declaration} ui = await import('helper') }
          return ui.other()
        }`,
      helper: 'export function other() { return -1 }',
      ui: "export { other } from 'edge';",
      edge: "export { other } from 'db';",
      db: "globalThis.ready = 1; export { other } from 'leaf';",
      leaf: 'export function other() { return globalThis.ready }',
    },
  });
  expect(runRoot(built, 'main.js')).toMatchObject({ error: null, logs: ['1:number'] });
});

// #12162. Load only b so earlier entries cannot initialize the shared chunks for it.
test.each([
  { pass: 1, binding: '{ K }', read: 'K' },
  { pass: 2, binding: '{ K }', read: 'K' },
  { pass: 2, binding: '* as ns', read: 'ns.K' },
])(
  'keeps the owner of $read before first with inlineConst.pass=$pass',
  async ({ pass, binding, read }) => {
    const built = await buildCase(`folded-owner-${pass}-${read}`, 'off', {
      input: { a: 'a', b: 'b', c: 'c', d: 'd' },
      inputOptions: {
        preserveEntrySignatures: 'allow-extension',
        optimization: { inlineConst: { mode: 'all', pass } },
        treeshake: { moduleSideEffects: [{ test: /^pure$/, sideEffects: false }] },
      },
      output: { strictExecutionOrder: false },
      modules: {
        a: "export { C, v } from 'owner';",
        b: `import ${binding} from 'composed'; import 'first'; import { v } from 'barrel'; __log(${read}, v);`,
        c: "import 'first'; export { v } from 'barrel';",
        d: "import 'first'; import 'composed';",
        composed: "import { C } from 'pure'; export const K = C * 2;",
        pure: "export { C } from 'owner';",
        owner: "__log('owner'); export const C = 10; export let v = 'v';",
        first: "__log('first');",
        barrel: "export { v } from 'owner'; __log('barrel');",
      },
    });
    // The second pass folds C into K, but importing K must still load owner before first.
    expect(runRoot(built, 'b.js')).toMatchObject({
      error: null,
      logs: ['owner:string', 'first:string', 'barrel:string', '20:number v:string'],
    });
  },
);

test.each([true, false])(
  'keeps the entry into a manual chunk cycle with treeshake=%s',
  async (treeshake) => {
    const built = await buildCase(`barrel-cycle-${treeshake}`, 'off', {
      input: { a: 'a', b: 'b', c: 'c' },
      inputOptions: { preserveEntrySignatures: 'allow-extension', treeshake },
      output: {
        strictExecutionOrder: false,
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [{ name: 'group', test: /^(barrel|pre)$/ }],
        },
      },
      modules: {
        a: "import { value } from 'owner'; import { id } from 'first'; export const read = () => id(value);",
        b: "import { id } from 'first'; import { value } from 'barrel'; export const result = id(value);",
        c: "export { id } from 'first';",
        first: 'export const id = x => x;',
        barrel: "export { value } from 'owner';",
        owner: "import 'pre'; export const value = globalThis.ready ?? 'unset';",
        pre: "globalThis.ready = 'ready';",
      },
    });
    // Entering the cycle through the group would run owner before pre sets ready.
    expect(runRoot(built, 'b.js')).toMatchObject({
      error: null,
      exports: { result: 'ready:string' },
    });
  },
);

// Importing owner puts read in its chunk. Importing read separately puts the cycle
// downstream of owner. The barrel is outside the cycle in both cases.
test.each(['owner', 'read'])(
  'preserves setup order when the earlier group imports %s outside the barrel',
  async (target) => {
    const built = await buildCase(`earlier-group-${target}`, 'off', {
      input: { a: 'a', b: 'b', c: 'c', d: 'd' },
      inputOptions: { preserveEntrySignatures: 'allow-extension' },
      output: {
        strictExecutionOrder: false,
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [{ name: 'group', test: /^(first|pre)$/ }],
        },
      },
      modules: {
        a: "import { value } from 'owner'; import { id } from 'first'; import 'barrel'; export const get = () => id(value);",
        b: "import 'prior'; import { id } from 'first'; import { value } from 'barrel'; export const result = id(value);",
        c: "import 'prior'; export { id } from 'first';",
        d: "export { value } from 'owner';",
        prior: "__log('prior');",
        first: `import { value } from '${target}'; export const id = x => x ?? value;`,
        barrel: "export { value } from 'owner'; __log('barrel');",
        owner: "import { value as read } from 'read'; export const value = read;",
        read: "import 'pre'; __log('read'); export const value = globalThis.ready ?? 'unset';",
        pre: "__log('pre'); globalThis.ready = 'ready';",
      },
    });
    expect(runRoot(built, 'b.js')).toMatchObject({
      error: null,
      logs: ['prior:string', 'pre:string', 'read:string', 'barrel:string'],
      exports: { result: 'ready:string' },
    });
  },
);

// Only b runs. Entry a gives read an earlier global order than init.
const runtimeModules = {
  'b.cjs': 'module.exports = 42;',
  'h.cjs': 'module.exports = 7;',
  host: "import 'h.cjs'; __log('host');",
  d: "import 'host';",
  barrel: "import 'host'; export { value } from 'read'; __log('barrel');",
};

test.each<{ name: string; extra: string; modules: Modules; entries?: string[] }>([
  {
    name: 'a namespace read from the same barrel',
    extra: "import * as ns from 'barrel'; export const check = () => ns.value;",
    entries: ['a', 'b', 'c'],
    modules: {},
  },
  {
    name: 'a star re-export from the same barrel',
    extra: "export * from 'barrel';",
    entries: ['a', 'b', 'c'],
    modules: {},
  },
  {
    name: 'second barrel',
    extra: "import { w } from 'barrel2'; export { w };",
    modules: {
      barrel2: "export { w } from 'init'; __log('barrel2');",
      d: "export { w } from 'barrel2';",
    },
  },
  {
    name: 'independent binding between owner and barrel',
    extra: "import { w } from 'barrel2'; export { w };",
    entries: ['a', 'b', 'c', 'w', 'd'],
    modules: {
      a: "import { value } from 'read'; import 'init'; export { value }; export { w } from 'w';",
      barrel2: "export { w } from 'w'; __log('barrel2');",
      w: 'export const w = {};',
      d: "import 'init'; export { w } from 'barrel2';",
    },
  },
  {
    name: 'removed forwarder',
    extra: "import { util } from 'fwd'; export { util };",
    modules: {
      fwd: "export { util } from 'util';",
      util: 'export function util() {}',
      d: "export { util } from 'util';",
    },
  },
  {
    name: 'CommonJS default',
    extra: "import cj from 'b.cjs'; export { cj };",
    entries: ['a', 'b', 'c'],
    modules: { 'b.cjs': 'module.exports = 1;' },
  },
  {
    name: 'merged entry',
    extra: "import 'd';",
    modules: { d: 'globalThis.extra = true;' },
  },
  {
    name: 'early runtime host',
    extra: "import 'b.cjs';",
    entries: ['d', 'a', 'b', 'c'],
    modules: runtimeModules,
  },
  {
    name: 'late runtime host',
    extra: "import 'b.cjs';",
    modules: runtimeModules,
  },
])(
  'keeps setup before the barrel dependencies with $name',
  async ({ name, extra, modules, entries = ['a', 'b', 'c', 'd'] }) => {
    const built = await buildCase(name, 'off', {
      input: Object.fromEntries(entries.map((id) => [id, id])),
      inputOptions: {
        preserveEntrySignatures: 'allow-extension',
        treeshake: { moduleSideEffects: [{ test: /^fwd$/, sideEffects: false }] },
      },
      output: { strictExecutionOrder: false },
      modules: {
        a: "import { value } from 'read'; import 'init'; export { value };",
        b: `import 'init'; import { value } from 'barrel'; ${extra} export const result = value;`,
        c: "export { value } from 'barrel';",
        init: "__log('init'); globalThis.ready = 'ready'; export const w = {};",
        read: "export const value = globalThis.ready ?? 'unset'; __log('read', value);",
        barrel: "export { value } from 'read'; __log('barrel');",
        ...modules,
      },
    });
    expect(runRoot(built, 'b.js')).toMatchObject({
      error: null,
      logs: [
        'init:string',
        ...('host' in modules ? ['host:string'] : []),
        'read:string ready:string',
        'barrel:string',
        ...('barrel2' in modules ? ['barrel2:string'] : []),
      ],
      exports: { result: 'ready:string' },
    });
  },
);

test('lets the barrel run its own dependencies before multiple owners', async () => {
  const built = await buildCase('multiple-owners', 'off', {
    input: { barrel: 'barrel', b: 'b', c: 'c', second: 'second', before: 'before' },
    inputOptions: { preserveEntrySignatures: 'allow-extension' },
    output: { strictExecutionOrder: false },
    modules: {
      b: "import 'init'; import { x, y } from 'barrel'; __log(x, y);",
      c: "import 'init'; export { x } from 'first';",
      init: "__log('init');",
      barrel:
        "import 'before'; export { x } from 'first'; export { y } from 'second'; __log('barrel');",
      before: "__log('before');",
      first: "__log('first'); export const x = 'very-long-string-constant';",
      second: "__log('second'); export const y = 2;",
    },
  });
  expect(runRoot(built, 'b.js')).toMatchObject({
    error: null,
    logs: [
      'init:string',
      'before:string',
      'first:string',
      'second:string',
      'barrel:string',
      'very-long-string-constant:string 2:number',
    ],
  });
});

// A removed forwarder can lead through a side-effectful module before reaching the
// declaration of the imported binding. That earlier load must still win.
test('keeps the earlier owner load hidden behind a removed forwarder', async () => {
  const built = await buildCase('hidden-owner', 'off', {
    input: { b: 'b', barrel: 'barrel', owner: 'owner', read: 'read' },
    inputOptions: {
      preserveEntrySignatures: 'allow-extension',
      treeshake: { moduleSideEffects: [{ test: /^fwd$/, sideEffects: false }] },
    },
    output: { strictExecutionOrder: false },
    modules: {
      b: "import { value } from 'fwd'; import 'read'; export { value };",
      fwd: "export { value } from 'intermediate';",
      intermediate: "import { x } from 'barrel'; __log(x); export { value } from 'leaf';",
      leaf: 'export const value = {};',
      read: "__log(globalThis.ready ?? 'unset');",
      barrel: "__log('barrel'); export { x } from 'owner';",
      owner: "globalThis.ready = 'ready'; export const x = {};",
    },
  });
  const result = runRoot(built, 'b.js');
  expect(result.error).toBeNull();
  expect(result.logs).toContain('ready:string');
});

// The early barrel keeps its effect but loses the load of owner through pure.
// A later barrel that still loads owner must not run the early effect first.
test.each([
  ['side-effect import', "import 'early';", 'value'],
  ['namespace', "import * as early from 'early';", 'early.value'],
  ['star', "export * from 'early';", 'value'],
  ['named', "import { value as early } from 'early';", 'early'],
])('keeps the owner before the earlier barrel (%s)', async (kind, early, read) => {
  const built = await buildCase(`earlier-barrel-${kind}`, 'off', {
    input: { a: 'a', b: 'b', c: 'c', d: 'd' },
    inputOptions: {
      preserveEntrySignatures: 'allow-extension',
      optimization: { inlineConst: false },
      treeshake: { moduleSideEffects: [{ test: /^pure$/, sideEffects: false }] },
    },
    output: { strictExecutionOrder: false },
    modules: {
      a: "export { value } from 'owner';",
      b: `${early} import 'first'; import { value } from 'barrel'; __log(${read}, value);`,
      c: "import 'first'; export { value } from 'barrel';",
      d: "import 'early';",
      early: "export * from 'pure'; __log('early');",
      pure: "export { value } from 'owner';",
      owner: "__log('owner'); export let value = 'v';",
      first: "__log('first');",
      barrel: "export { value } from 'owner'; __log('barrel');",
    },
  });
  expect(runRoot(built, 'b.js')).toMatchObject({
    error: null,
    logs: ['owner:string', 'early:string', 'first:string', 'barrel:string', 'v:string v:string'],
  });
});

// When early still loads owner, its import can run after setup. Protecting every
// source path to owner would pin the direct import ahead of first instead.
test('allows setup before an earlier chunk that still loads the owner', async () => {
  const built = await buildCase('earlier-barrel-kept-load', 'off', {
    input: { a: 'a', b: 'b', c: 'c', d: 'd' },
    inputOptions: {
      preserveEntrySignatures: 'allow-extension',
      optimization: { inlineConst: false },
    },
    output: { strictExecutionOrder: false },
    modules: {
      a: "export { value } from 'owner';",
      b: "import 'first'; import 'early'; export { value } from 'barrel';",
      c: "import 'first'; export { value } from 'barrel';",
      d: "import 'first'; import 'early';",
      early: "export { value } from 'owner'; __log('early');",
      first: "__log('first');",
      owner: "__log('owner'); export let value = 'v';",
      barrel: "export { value } from 'owner'; __log('barrel');",
    },
  });
  expect(runRoot(built, 'b.js')).toMatchObject({
    error: null,
    logs: ['first:string', 'owner:string', 'early:string', 'barrel:string'],
    exports: { value: 'v:string' },
  });
});

test.each([
  ['ReferenceError', 'export const w = x; const x = {};'],
  ['TypeError', 'export const w = class extends 0 {};'],
])('runs the owner before an unranked dependency throws a %s', async (name, w) => {
  const built = await buildCase(`throwing-leaf-${name}`, 'off', {
    input: { a: 'a', b: 'b', c: 'c', w: 'w', d: 'd' },
    inputOptions: { preserveEntrySignatures: 'allow-extension' },
    output: { strictExecutionOrder: false },
    modules: {
      a: "import 'init'; export { value } from 'owner'; export { w } from 'w';",
      b: "import 'init'; import { value } from 'barrel'; export { w } from 'barrel2'; export const result = value;",
      c: "import 'init'; export { value } from 'barrel';",
      d: "import 'init'; export { w } from 'barrel2';",
      init: "__log('init');",
      owner: "__log('owner'); export let value = 'v';",
      barrel: "globalThis.maybeEffect?.(); export { value } from 'owner';",
      barrel2: "__log('barrel2'); export { w } from 'w';",
      w,
    },
  });
  expect(runRoot(built, 'b.js')).toMatchObject({
    logs: ['init:string', 'owner:string'],
    error: { name },
  });
});
