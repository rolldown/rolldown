import { execFileSync } from 'node:child_process';
import type { OutputOptions } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

async function compile(modules: Record<string, string>, output: OutputOptions): Promise<string> {
  const bundle = await rolldown({
    input: 'entry.js',
    plugins: [
      {
        name: 'virtual',
        resolveId: (id) => (Object.hasOwn(modules, id) ? id : undefined),
        load: (id) => modules[id],
      },
    ],
  });

  try {
    const result = await bundle.generate({ format: 'esm', ...output });
    expect(result.output).toHaveLength(1);
    return result.output[0].code;
  } finally {
    await bundle.close();
  }
}

function run(code: string): string {
  return execFileSync(process.execPath, ['--input-type=module', '-e', code], {
    encoding: 'utf8',
  }).trim();
}

test.each([
  { name: 'unwrapped', output: { strictExecutionOrder: false }, dynamic: false, wrapped: false },
  {
    name: 'strict execution order',
    output: { strictExecutionOrder: true },
    dynamic: false,
    wrapped: true,
  },
  {
    name: 'inlined dynamic import',
    output: { codeSplitting: false },
    dynamic: true,
    wrapped: true,
  },
])('removes unused closure factories ($name)', async ({ output, dynamic, wrapped }) => {
  const code = await compile(
    {
      'entry.js': `
      import { used } from './library.js';
      console.log(used());
      ${dynamic ? "console.log(await import('./library.js').then(({ used }) => used()));" : ''}
    `,
      './library.js': `
      import { heavy } from './heavy.js';
      const wrap = (fn) => () => fn();
      export const used = () => 'used';
      export const unused = wrap(heavy);
    `,
      './heavy.js': "export const heavy = () => 'dead dependency marker';",
    },
    output,
  );

  expect(run(code)).toBe(dynamic ? 'used\nused' : 'used');
  expect(code.includes('__esmMin')).toBe(wrapped);
  expect(code).not.toContain('dead dependency marker');
});

test.each([false, true])(
  'keeps observable effects and a captured dynamic import (minify: %s)',
  async (minify) => {
    const code = await compile(
      {
        'entry.js': `
      import { load } from './library.js';
      console.log((await load()).value);
    `,
        './library.js': `
      const wrap = (fn) => () => fn();
      const unused = wrap(console.log('argument evaluated'));
      const withDefault = (fn = console.log('default evaluated')) => () => fn();
      withDefault();
      const fromBody = (fn) => {
        console.log('body evaluated');
        return () => fn();
      };
      fromBody(() => {});
      export const load = wrap(() => import('./live.js'));
    `,
        './live.js': "export const value = 'live dependency';",
      },
      { strictExecutionOrder: true, codeSplitting: false, minify },
    );

    expect(run(code)).toBe(
      'argument evaluated\ndefault evaluated\nbody evaluated\nlive dependency',
    );
  },
);
