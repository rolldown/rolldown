import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { InputOptions, OutputOptions } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

interface Scenario {
  files: Record<string, string>;
  entries: Record<string, string>;
  format: 'esm' | 'cjs';
  externals?: Record<string, string>;
  inputOptions?: Partial<InputOptions>;
  outputOptions?: Partial<OutputOptions>;
}

async function buildAndRun(
  scenario: Scenario,
  entriesToRun: string[],
): Promise<Record<string, { code: number | null; trace: string[]; stderr: string }>> {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-external-star-order-'));
  try {
    const extFiles = scenario.externals ?? {
      ext0: `console.log('ext0'); exports.e0 = 0;`,
      ext1: `console.log('ext1'); exports.e1 = 1;`,
    };
    for (const [name, code] of Object.entries(extFiles)) {
      const pkgDir = path.join(dir, 'node_modules', name);
      fs.mkdirSync(pkgDir, { recursive: true });
      fs.writeFileSync(path.join(pkgDir, 'package.json'), '{"main":"index.cjs"}\n');
      fs.writeFileSync(path.join(pkgDir, 'index.cjs'), code);
    }
    for (const [relPath, code] of Object.entries(scenario.files)) {
      const fullPath = path.join(dir, relPath);
      fs.mkdirSync(path.dirname(fullPath), { recursive: true });
      fs.writeFileSync(fullPath, code);
    }

    const input = Object.fromEntries(
      Object.entries(scenario.entries).map(([name, rel]) => [name, path.join(dir, rel)]),
    );
    const outDir = path.join(dir, 'dist');
    const suffix = scenario.format === 'cjs' ? '.cjs' : '.mjs';
    const bundle = await rolldown({
      input,
      cwd: dir,
      external: Object.keys(extFiles),
      onwarn() {},
      ...scenario.inputOptions,
    });
    try {
      await bundle.write({
        dir: outDir,
        format: scenario.format,
        entryFileNames: `[name]${suffix}`,
        chunkFileNames: `[name]-[hash]${suffix}`,
        ...scenario.outputOptions,
      });
    } finally {
      await bundle.close();
    }

    const results: Record<string, { code: number | null; trace: string[]; stderr: string }> = {};
    for (const entryName of entriesToRun) {
      const file = path.join(outDir, `${entryName}${suffix}`);
      const loader =
        scenario.format === 'cjs'
          ? 'const { createRequire } = await import("node:module"); createRequire(process.argv[1])(process.argv[1]);'
          : 'const { pathToFileURL } = await import("node:url"); await import(pathToFileURL(process.argv[1]));';
      const proc = spawnSync(process.execPath, ['--input-type=module', '-e', loader, file], {
        encoding: 'utf8',
        timeout: 10_000,
      });
      results[entryName] = {
        code: proc.status,
        trace: proc.stdout.trim().split('\n').filter(Boolean),
        stderr: proc.stderr,
      };
    }
    return results;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

const setupGuardExt0 = `
console.log('ext0');
if (globalThis.setup !== true) throw new Error('setup must run before ext0');
exports.ready = true;
`;

test('CJS pure external read by another entry does not hoist ext0 ahead of setup', async () => {
  const res = await buildAndRun(
    {
      format: 'cjs',
      entries: { main: 'main.mjs', other: 'other.mjs' },
      files: {
        'main.mjs': `import './setup.mjs'; export * from 'ext0'; import './later.mjs';`,
        'setup.mjs': `globalThis.setup = true; console.log('setup');`,
        'later.mjs': `export * from 'ext1';`,
        'other.mjs': `import { pure } from 'ext1'; console.log('other', pure);`,
      },
      externals: {
        ext0: setupGuardExt0,
        ext1: `exports.pure = 1;`,
      },
      inputOptions: {
        treeshake: { moduleSideEffects: (id) => id !== 'ext1' },
      },
    },
    ['main', 'other'],
  );

  expect(res.main.code).toBe(0);
  expect(res.main.trace).toEqual(['setup', 'ext0']);
  expect(res.other.code).toBe(0);
  expect(res.other.trace).toEqual(['other 1']);
});

test('CJS entry-local setup guard ignores earlier unrelated entry exec_order', async () => {
  const res = await buildAndRun(
    {
      format: 'cjs',
      entries: { unrelated: 'unrelated.mjs', main: 'main.mjs', other: 'other.mjs' },
      files: {
        'unrelated.mjs': `import 'ext0';`,
        'main.mjs': `import './setup.mjs'; export * from 'ext0'; export * from './later.mjs';`,
        'setup.mjs': `globalThis.setup = true; console.log('setup');`,
        'later.mjs': `export * from 'ext1'; export const v = 1;`,
        'other.mjs': `import { v } from './later.mjs'; console.log('other', v);`,
      },
      externals: {
        ext0: setupGuardExt0,
        ext1: `console.log('ext1'); exports.e1 = 1;`,
      },
    },
    ['main', 'other'],
  );

  expect(res.main.code).toBe(0);
  expect(res.main.trace).toEqual(['ext1', 'setup', 'ext0']);
  expect(res.other.code).toBe(0);
  expect(res.other.trace).toEqual(['ext1', 'other 1']);
});

test('CJS mutable binding capture before entry star is not bypassed by hoisting', async () => {
  const res = await buildAndRun(
    {
      format: 'cjs',
      entries: { main: 'main.mjs', state: 'state.mjs', other: 'other.mjs' },
      files: {
        'main.mjs': `import { snapshot } from './capture.mjs'; export * from 'ext0'; export * from './later.mjs'; console.log('snapshot', snapshot); if (snapshot !== 0) throw new Error('snapshot must precede ext0');`,
        'capture.mjs': `import { value } from './state.mjs'; export const snapshot = value;`,
        'state.mjs': `export let value = 0; globalThis.setValue = (v) => { value = v; };`,
        'later.mjs': `export * from 'ext1'; export const v = 1;`,
        'other.mjs': `import { v } from './later.mjs'; console.log('other', v);`,
      },
      externals: {
        ext0: `console.log('ext0'); globalThis.setValue(1); exports.ready = true;`,
        ext1: `console.log('ext1'); exports.e1 = 1;`,
      },
    },
    ['main', 'other'],
  );

  expect(res.main.code).toBe(0);
  expect(res.main.trace).toEqual(['ext1', 'snapshot 0', 'ext0']);
  expect(res.other.code).toBe(0);
  expect(res.other.trace).toEqual(['ext1', 'other 1']);
});

test.each(['esm', 'cjs'] as const)(
  'sibling entry importing entry before ext0 does not block entry star order (%s)',
  async (format) => {
    const res = await buildAndRun(
      {
        format,
        entries: { a: 'a.mjs', b: 'b.mjs', c: 'c.mjs' },
        files: {
          'a.mjs': `export * from 'ext1'; export * from './shared.mjs'; export const unique = 1;`,
          'b.mjs': `import { v2 } from './shared.mjs'; export const fromB = v2;`,
          'c.mjs': `import { unique } from './a.mjs'; import 'ext0'; console.log('c', unique);`,
          'shared.mjs': `export * from 'ext0'; export const v2 = 'val-2';`,
        },
        inputOptions: { preserveEntrySignatures: 'allow-extension' },
      },
      ['a', 'b', 'c'],
    );

    expect(res.a.trace).toEqual(['ext1', 'ext0']);
    expect(res.c.trace).toEqual(['ext1', 'ext0', 'c 1']);
    expect(res.b.trace).toEqual(['ext0']);
  },
);

test('entry cycle and CJS shared dependency preserve earlier sibling external order', async () => {
  const ext1BeforeExt0 = {
    ext0: `console.log('ext0'); if (!globalThis.ext1Ran) throw new Error('ext1 must run before ext0'); exports.e0 = 0;`,
    ext1: `console.log('ext1'); globalThis.ext1Ran = true; exports.e1 = 1;`,
  };

  const cycleRes = await buildAndRun(
    {
      format: 'esm',
      entries: { e0: 'm0.mjs', e2: 'm2.mjs' },
      files: {
        'm0.mjs': `export * from 'ext0'; export * from './m2.mjs';`,
        'm2.mjs': `import './m3.mjs'; import './m0.mjs';`,
        'm3.mjs': `export * from 'ext1';`,
      },
      externals: ext1BeforeExt0,
    },
    ['e2'],
  );
  expect(cycleRes.e2.code).toBe(0);
  expect(cycleRes.e2.trace).toEqual(['ext1', 'ext0']);

  const cjsRes = await buildAndRun(
    {
      format: 'cjs',
      entries: { e0: 'm0.mjs', e1: 'm1.mjs' },
      files: {
        'm0.mjs': `export * from 'ext0'; export * from './m3.mjs';`,
        'm1.mjs': `export * from './m2.mjs'; import './m0.mjs';`,
        'm2.mjs': `import './m3.mjs';`,
        'm3.mjs': `import 'ext1';`,
      },
      externals: ext1BeforeExt0,
    },
    ['e1'],
  );
  expect(cjsRes.e1.code).toBe(0);
  expect(cjsRes.e1.trace).toEqual(['ext1', 'ext0']);
});

test.each<{
  label: string;
  strict: boolean;
  entries: Record<string, string>;
  groups?: { name: string; test: RegExp }[];
  expectedMain: string[];
}>([
  {
    label: 'shared chunk',
    strict: true,
    entries: { main: 'main.mjs', other: 'other.mjs', third: 'third.mjs' },
    expectedMain: ['ext1', 'setup', 'ext0'],
  },
  {
    label: 'explicit entry',
    strict: true,
    entries: { main: 'main.mjs', other: 'other.mjs', setup: 'setup.mjs' },
    expectedMain: ['ext1', 'setup', 'ext0'],
  },
  {
    label: 'manual chunk',
    strict: true,
    entries: { main: 'main.mjs', other: 'other.mjs', third: 'third.mjs' },
    groups: [{ name: 'grp', test: /setup\.mjs$/ }],
    expectedMain: ['ext1', 'setup', 'ext0'],
  },
  {
    label: 'non-strict shared chunk preserves setup -> ext0 -> ext1',
    strict: false,
    entries: { main: 'main.mjs', other: 'other.mjs', third: 'third.mjs' },
    expectedMain: ['setup', 'ext0', 'ext1'],
  },
])('CJS setup in separate chunk ($label)', async ({ strict, entries, groups, expectedMain }) => {
  const res = await buildAndRun(
    {
      format: 'cjs',
      entries,
      files: {
        'main.mjs': `import './setup.mjs'; export * from 'ext0'; export * from './later.mjs';`,
        'setup.mjs': `globalThis.setup = true; console.log('setup');`,
        'later.mjs': `export * from 'ext1'; export const v = 1;`,
        'other.mjs': `import { v } from './later.mjs'; console.log('other', v);`,
        'third.mjs': `import './setup.mjs'; console.log('third');`,
      },
      externals: {
        ext0: setupGuardExt0,
        ext1: `console.log('ext1'); exports.e1 = 1;`,
      },
      outputOptions: {
        strictExecutionOrder: strict,
        ...(groups ? { codeSplitting: { includeDependenciesRecursively: false, groups } } : {}),
      },
    },
    ['main', 'other'],
  );

  expect(res.main.code).toBe(0);
  expect(res.main.trace).toEqual(expectedMain);
  expect(res.other.code).toBe(0);
  expect(res.other.trace).toEqual(['ext1', 'other 1']);
});

test.each([false, true])(
  'CJS common-chunk shared forwarder does not promote ext0 ahead of setup (strict=%s)',
  async (strict) => {
    const res = await buildAndRun(
      {
        format: 'cjs',
        entries: { a: 'a.mjs', b: 'b.mjs', other: 'other.mjs' },
        files: {
          'a.mjs': `import './setup.mjs'; export * from './fwd.mjs';`,
          'b.mjs': `export * from './fwd.mjs';`,
          'fwd.mjs': `export * from 'ext0'; export * from './later.mjs';`,
          'setup.mjs': `globalThis.setup = true; console.log('setup');`,
          'later.mjs': `export * from 'ext1'; export const v = 1;`,
          'other.mjs': `import { v } from './later.mjs'; console.log('other', v);`,
        },
        externals: {
          ext0: setupGuardExt0,
          ext1: `console.log('ext1'); exports.e1 = 1;`,
        },
        outputOptions: { strictExecutionOrder: strict },
      },
      ['a', 'other'],
    );

    expect(res.a.code).toBe(0);
    expect(res.a.trace).toEqual(['ext1', 'setup', 'ext0']);
    expect(res.other.code).toBe(0);
    expect(res.other.trace).toEqual(['ext1', 'other 1']);
  },
);
