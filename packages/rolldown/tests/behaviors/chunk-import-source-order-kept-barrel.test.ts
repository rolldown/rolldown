import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

const effect = (name: string) => `globalThis.events.push(${JSON.stringify(name)});`;

interface Case {
  name: string;
  files: Record<string, string>;
  input: Record<string, string>;
  entry: string;
  preserveModules?: boolean;
  purePattern?: RegExp;
  expectedEvents: string[];
  expectedValue: unknown;
}

async function runCase(c: Case, format: 'esm' | 'cjs') {
  const root = await mkdtemp(path.join(tmpdir(), 'rolldown-kept-barrel-'));
  try {
    for (const [rel, content] of Object.entries(c.files)) {
      const full = path.join(root, rel);
      await mkdir(path.dirname(full), { recursive: true });
      await writeFile(full, content);
    }
    const dir = path.join(root, 'dist');
    const bundle = await rolldown({
      cwd: root,
      input: c.input,
      treeshake: c.purePattern
        ? { moduleSideEffects: (id) => !c.purePattern!.test(id) }
        : undefined,
    });
    try {
      await bundle.write({ dir, format, preserveModules: c.preserveModules });
    } finally {
      await bundle.close();
    }
    await writeFile(
      path.join(dir, 'package.json'),
      JSON.stringify({ type: format === 'esm' ? 'module' : 'commonjs' }),
    );
    const entryUrl = pathToFileURL(path.join(dir, `${c.entry}.js`)).href;
    const stdout = execFileSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `globalThis.events = []; const m = await import(${JSON.stringify(entryUrl)}); const fn = m.run ?? m.default.run; console.log(JSON.stringify({ events: globalThis.events, value: fn(true) }));`,
      ],
      { cwd: root, encoding: 'utf8', timeout: 5_000 },
    );
    expect(JSON.parse(stdout.trim())).toEqual({
      events: c.expectedEvents,
      value: c.expectedValue,
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

const A_VAL = 'a-long-string-constant-val';
const B_VAL = 'b-long-string-constant-val';

const cases: Case[] = [
  {
    name: 'namespace constant read keeps barrel preceding dep before owner',
    files: {
      'setup.js': effect('setup'),
      'eff.js': `${effect('eff')} export const E = '${A_VAL}';`,
      'first.js': effect('first'),
      'barrel.js': `import './setup.js'; ${effect('barrel')} export { E } from './eff.js';`,
      'e0.js': `import { E } from './barrel.js'; export const live = () => E;`,
      'e1.js': `import './first.js'; import * as b from './barrel.js'; ${effect('e1')} export const run = (x) => x && b.E;`,
      'e2.js': `import './first.js'; import { E } from './eff.js'; export const live2 = () => E;`,
      'e3.js': `import './setup.js';`,
    },
    input: { e0: './e0.js', e1: './e1.js', e2: './e2.js', e3: './e3.js' },
    entry: 'e1',
    expectedEvents: ['first', 'setup', 'eff', 'barrel', 'e1'],
    expectedValue: A_VAL,
  },
  {
    name: 'removed forwarders with reversed import specifiers',
    files: {
      'first.js': effect('first'),
      'a.js': `${effect('A')} export const A = '${A_VAL}';`,
      'b.js': `${effect('B')} export const B = '${B_VAL}';`,
      'mid-a.js': `export { A } from './a.js';`,
      'mid-b.js': `export { B } from './b.js';`,
      'barrel.js': `export { A } from './mid-a.js'; export { B } from './mid-b.js'; ${effect('barrel')}`,
      'entry.js': `import './first.js'; import { B, A } from './barrel.js'; ${effect('entry')} export const run = (x) => x && [A, B];`,
    },
    input: { entry: './entry.js' },
    entry: 'entry',
    preserveModules: true,
    purePattern: /mid-[ab]\.js$/,
    expectedEvents: ['first', 'A', 'B', 'barrel', 'entry'],
    expectedValue: [A_VAL, B_VAL],
  },
  {
    name: 'unused import alias does not borrow liveness from later direct import',
    files: {
      'setup.js': effect('setup'),
      'a.js': `${effect('A')} export const A = '${A_VAL}';`,
      'mid-a.js': `export { A } from './a.js';`,
      'barrel.js': `import './setup.js'; export { A } from './mid-a.js'; ${effect('barrel')}`,
      'entry.js': `import { A as unused } from './barrel.js'; import { A } from './a.js'; ${effect('entry')} export const run = (x) => x && A;`,
    },
    input: { entry: './entry.js' },
    entry: 'entry',
    preserveModules: true,
    purePattern: /mid-a\.js$/,
    expectedEvents: ['setup', 'barrel', 'A', 'entry'],
    expectedValue: A_VAL,
  },
  {
    name: 'live re-export through removed forwarder stays after barrel preceding dep',
    files: {
      'setup.js': effect('setup'),
      'a.js': `${effect('A')} export const A = () => '${A_VAL}';`,
      'mid-a.js': `export { A } from './a.js';`,
      'barrel.js': `import './setup.js'; export { A } from './mid-a.js'; ${effect('barrel')}`,
      'entry.js': `import { A } from './barrel.js'; ${effect('entry')} export const run = (x) => x && A();`,
    },
    input: { entry: './entry.js' },
    entry: 'entry',
    preserveModules: true,
    purePattern: /mid-a\.js$/,
    expectedEvents: ['setup', 'A', 'barrel', 'entry'],
    expectedValue: A_VAL,
  },
  {
    name: 'same-chunk barrel ranks removed-forwarder owner at its barrel record',
    files: {
      'a.js': `${effect('A')} export const A = '${A_VAL}';`,
      'b.js': `${effect('B')} export const B = '${B_VAL}';`,
      'mid-a.js': `export { A } from './a.js';`,
      'barrel.js': `export { A } from './mid-a.js'; export { B } from './b.js'; ${effect('barrel')}`,
      'from-a.js': `export { A } from './a.js';`,
      'from-b.js': `export { B } from './b.js';`,
      'entry.js': `import { B, A } from './barrel.js'; ${effect('entry')} export const run = (x) => x && [A, B];`,
    },
    input: { 'from-b': './from-b.js', entry: './entry.js', 'from-a': './from-a.js' },
    entry: 'entry',
    purePattern: /mid-a\.js$/,
    expectedEvents: ['A', 'B', 'barrel', 'entry'],
    expectedValue: [A_VAL, B_VAL],
  },
  {
    name: 'owner reached by later setup after removed forwarder still hoists before barrel',
    files: {
      'a.js': `${effect('A')} export const A = '${A_VAL}';`,
      'b.js': `${effect('B')} export const B = '${B_VAL}';`,
      'mid-b.js': `export { B } from './b.js';`,
      'setup.js': `import './b.js'; ${effect('setup')}`,
      'barrel.js': `export { B } from './mid-b.js'; export { A } from './a.js'; import './setup.js'; ${effect('barrel')}`,
      'entry.js': `import { A, B } from './barrel.js'; ${effect('entry')} export const run = (x) => x && [A, B];`,
    },
    input: { entry: './entry.js' },
    entry: 'entry',
    preserveModules: true,
    purePattern: /mid-b\.js$/,
    expectedEvents: ['B', 'A', 'setup', 'barrel', 'entry'],
    expectedValue: [A_VAL, B_VAL],
  },
  {
    name: 'split imports with consumer chunk cycle promote earlier barrel owner',
    files: {
      'a.js': `import './entry.js'; ${effect('A')} export const A = '${A_VAL}';`,
      'b.js': `${effect('B')} export const B = '${B_VAL}';`,
      'mid-b.js': `export { B } from './b.js';`,
      'barrel.js': `export { A } from './a.js'; export { B } from './mid-b.js'; ${effect('barrel')}`,
      'entry.js': `import { B } from './barrel.js'; import { A } from './barrel.js'; ${effect('entry')} export const run = (x) => x && [A, B];`,
    },
    input: { entry: './entry.js' },
    entry: 'entry',
    preserveModules: true,
    purePattern: /mid-b\.js$/,
    expectedEvents: ['A', 'B', 'barrel', 'entry'],
    expectedValue: [A_VAL, B_VAL],
  },
];

test.each(cases.flatMap((c) => (['esm', 'cjs'] as const).map((format) => ({ ...c, format }))))(
  '$name ($format)',
  async (c) => {
    await runCase(c, c.format);
  },
);
