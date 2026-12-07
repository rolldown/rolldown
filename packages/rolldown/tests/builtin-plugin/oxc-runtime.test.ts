import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { rolldown } from 'rolldown';
import { oxcRuntimePlugin } from 'rolldown/experimental';
import { expect, test } from 'vitest';

const plugin = oxcRuntimePlugin() as unknown as {
  resolveId: { handler: Function; order: string };
  load: { handler: Function; order: string };
};

const runtimeDir = dirname(
  createRequire(import.meta.url).resolve('@oxc-project/runtime/package.json'),
);

function readRuntimeHelper(name: string, esm: boolean) {
  return readFile(join(runtimeDir, 'src/helpers', esm ? 'esm' : '', `${name}.js`), 'utf8');
}

test('resolveId resolves oxc runtime helper to virtual module', async () => {
  const result = await plugin.resolveId.handler('@oxc-project/runtime/helpers/objectSpread2.js');
  // Non-`require` callers get routed to the ESM variant under `helpers/esm/`.
  // oxlint-disable-next-line no-control-regex
  expect(result.id).toMatch(/^\0@oxc-project\+runtime@[\d.]+\/helpers\/esm\/objectSpread2\.js$/);
});

test('resolveId returns null for non-matching specifier', async () => {
  const result = await plugin.resolveId.handler('some-random-module');
  expect(result).toBeNull();
});

test('load returns the original ESM and CJS helper code', async () => {
  const resolved = await plugin.resolveId.handler('@oxc-project/runtime/helpers/objectSpread2.js');
  const esmResult = await plugin.load.handler(resolved.id);
  expect(esmResult.code).toBe(await readRuntimeHelper('objectSpread2', true));
  expect(esmResult.description).toContain('@oxc-project/runtime');

  const cjsId = resolved.id.replace('/helpers/esm/', '/helpers/');
  const cjsResult = await plugin.load.handler(cjsId);
  expect(cjsResult.code).toBe(await readRuntimeHelper('objectSpread2', false));

  const repeatedResult = await plugin.load.handler(resolved.id);
  expect(repeatedResult.code).toBe(esmResult.code);
});

test('load returns a large helper and rejects an unknown helper', async () => {
  const resolved = await plugin.resolveId.handler(
    '@oxc-project/runtime/helpers/regeneratorRuntime.js',
  );
  const result = await plugin.load.handler(resolved.id);
  expect(result.code).toBe(await readRuntimeHelper('regeneratorRuntime', true));

  const unknownId = resolved.id.replace('regeneratorRuntime.js', 'unknown.js');
  expect(await plugin.load.handler(unknownId)).toBeNull();
});

test('has order', async () => {
  expect(plugin.resolveId.order).toBe('pre');
  expect(plugin.load.order).toBe('pre');
});

test.each(['import', 'require'] as const)(
  'bundled decorator access rejects non-object receivers with %s',
  async (kind) => {
    const helperImports = ['decorateElement', 'decoratorStart'].map((name) => {
      const specifier = `'@oxc-project/runtime/helpers/${name}.js'`;
      return kind === 'import'
        ? `import ${name} from ${specifier};`
        : `const ${name} = require(${specifier});`;
    });
    const entry = `
      ${helperImports.join(' ')}
      export let access;
      const decorator = (_, context) => { access = context.access; };
      decorateElement(decoratorStart(undefined), 5, 'x', [[undefined, decorator]], class {});
    `;
    const bundle = await rolldown({
      input: 'entry',
      plugins: [
        {
          name: 'entry',
          resolveId: (id) => (id === 'entry' ? id : undefined),
          load: (id) => (id === 'entry' ? entry : undefined),
        },
        oxcRuntimePlugin(),
      ],
    });
    try {
      const {
        output: [chunk],
      } = await bundle.generate({ format: 'esm' });
      const { access } = await import(`data:text/javascript,${encodeURIComponent(chunk.code)}`);
      expect(() => access.get(1)).toThrow(TypeError);
      expect(() => access.set(1, 2)).toThrow(TypeError);
      const receiver = { x: 3 };
      expect(access.get(receiver)).toBe(3);
      access.set(receiver, 4);
      expect(receiver.x).toBe(4);
    } finally {
      await bundle.close();
    }
  },
);
