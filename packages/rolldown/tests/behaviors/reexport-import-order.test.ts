import { expect, test } from 'vitest';
import { buildCase, runRoot, type Modules } from '../src/inline-common-chunks/harness';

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
