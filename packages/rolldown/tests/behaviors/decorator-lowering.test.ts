import { mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import vm from 'node:vm';

import type { InputOptions } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, onTestFinished, test } from 'vitest';

const source = `
  function increment(method) {
    return function () { return method.call(this) + 1 }
  }
  class Counter {
    accessor value = 2;
    @increment count() { return this.value }
  }
  globalThis.result = new Counter().count();
`;

async function bundleJs(entry: string, transform: InputOptions['transform']) {
  await using bundle = await rolldown({
    input: 'entry.js',
    transform,
    plugins: [
      {
        name: 'virtual',
        resolveId: (id) => (id === 'entry.js' ? id : null),
        load: (id) => (id === 'entry.js' ? entry : null),
      },
    ],
  });
  const { output } = await bundle.generate({ format: 'iife' });
  return output[0].code;
}

test.each([
  { target: undefined, lower: undefined, lowered: false },
  { target: 'esnext', lower: true, lowered: true },
  { target: 'es2026', lower: undefined, lowered: true },
  { target: 'es2022', lower: false, lowered: false },
])('JS decorators with target $target and lower $lower', async ({ target, lower, lowered }) => {
  const code = await bundleJs(source, { target, decorator: { lower } });
  if (lowered) {
    expect(code).not.toContain('@increment');
    expect(code).not.toContain('accessor value');
    const context = { result: undefined };
    vm.runInNewContext(code, context);
    expect(context.result).toBe(3);
  } else {
    expect(code).toContain('@increment');
    expect(code).toContain('accessor value');
  }
});

test.each(['es2026', 'es2022'])(
  'decorated JS uses legacy decorators from tsconfig at %s',
  async (target) => {
    const cwd = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-js-decorators-')));
    onTestFinished(() => rm(cwd, { recursive: true, force: true }));
    await writeFile(
      path.join(cwd, 'tsconfig.json'),
      JSON.stringify({ compilerOptions: { allowJs: true, experimentalDecorators: true } }),
    );
    await writeFile(
      path.join(cwd, 'entry.js'),
      `
        function replace(target, key, descriptor) { descriptor.value = () => 2 }
        class Counter { @replace count() { return 1 } }
        globalThis.result = new Counter().count();
      `,
    );
    await using bundle = await rolldown({
      cwd,
      input: './entry.js',
      tsconfig: true,
      transform: { target },
    });
    const { output } = await bundle.generate({ format: 'iife' });
    const context = { result: undefined };
    vm.runInNewContext(output[0].code, context);
    expect(context.result).toBe(2);
  },
);

test.each([{ target: 'es2026' }, { decorator: { lower: true } }])(
  'lowers decorators introduced by define with %j',
  async (transform) => {
    const code = await bundleJs('globalThis.result = new FEATURE().count()', {
      ...transform,
      define: { FEATURE: 'class { @replace count() { return 1 } }' },
    });
    expect(code).not.toContain('@replace');
    const context = { replace: () => () => 2, result: undefined };
    vm.runInNewContext(code, context);
    expect(context.result).toBe(2);
  },
);
