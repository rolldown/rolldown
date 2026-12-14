import { expect, test } from 'vitest';
import { buildCase, runRoot } from '../src/inline-common-chunks/harness';

// #12162. Load only b so earlier entries cannot initialize the shared chunks for it.
test.each([1, 2])(
  'keeps the import order of a folded constant with inlineConst.pass=%i',
  async (pass) => {
    const built = await buildCase(`folded-owner-${pass}`, 'off', {
      input: { a: 'a', b: 'b', c: 'c', d: 'd' },
      inputOptions: {
        preserveEntrySignatures: 'allow-extension',
        optimization: { inlineConst: { mode: 'all', pass } },
        treeshake: { moduleSideEffects: [{ test: /^pure$/, sideEffects: false }] },
      },
      output: { strictExecutionOrder: false },
      modules: {
        a: "export { C, v } from 'owner';",
        b: "import { K } from 'composed'; import 'first'; import { v } from 'barrel'; __log(K, v);",
        c: "import 'first'; export { v } from 'barrel';",
        d: "import 'first';",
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
