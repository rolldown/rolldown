import { rolldown } from 'rolldown';
import type { InputOptions, Plugin } from 'rolldown';
import { describe, expect, test } from 'vitest';
import { getOutputChunk } from './src/utils';

const fixturePlugin: Plugin = {
  name: 'inline-const-fixture',
  resolveId(id) {
    if (id.startsWith('virtual:')) return '\0' + id;
  },
  load(id) {
    if (id === '\0virtual:index') {
      return `export { read } from 'virtual:logical';\nexport * from 'virtual:main';`;
    }
    if (id === '\0virtual:logical') {
      return "import { X } from 'virtual:foo'; export const read = x => x && X;";
    }
    if (id === '\0virtual:branch') {
      return "import { X } from 'virtual:foo'; export const read = x => (x === X ? 1 : 2); export function check(x) { if (x === X) return 1; return 0; }";
    }
    if (id === '\0virtual:namespace') {
      return "import * as foo from 'virtual:foo'; export const read = x => x && foo.X; export const len = x => x && foo.X.length;";
    }
    if (id === '\0virtual:prop') {
      return "import { X } from 'virtual:foo'; export const len = x => x && X.length;";
    }
    if (id === '\0virtual:mixed') {
      return "import { X } from 'virtual:foo'; export const read = x => [x && X, X];";
    }
    if (id === '\0virtual:ns-mixed') {
      return "import * as foo from 'virtual:foo'; export const read = x => [x && foo.X, foo.X];";
    }
    if (id === '\0virtual:main') {
      return `import { X } from 'virtual:foo';\nconsole.log(X);\nconsole.log(X);\nconsole.log(X);`;
    }
    if (id === '\0virtual:foo') {
      return `export const X = 'shared-constant'; export const TINY = 7;`;
    }
    if (id === '\0virtual:tiny') {
      return "import { TINY } from 'virtual:foo'; export const read = () => TINY;";
    }
    if (id === '\0virtual:effectful') {
      return `globalThis.__inlineConstEffect = true;\nexport const X = 'shared-constant';`;
    }
    if (id === '\0virtual:effectful-logical') {
      return "import { X } from 'virtual:effectful'; export const read = x => x && X;";
    }
    if (id === '\0virtual:effectful-main') {
      return "import { X } from 'virtual:effectful'; export const read = () => console.log(X);";
    }
  },
};

async function bundle(optimization?: InputOptions['optimization']) {
  const b = await rolldown({
    input: 'virtual:main',
    optimization,
    plugins: [fixturePlugin],
  });
  const result = await b.generate({ format: 'esm' });
  await b.close();
  return result.output[0].code;
}

describe('optimization.inlineConst', () => {
  test.each([false, true])(
    'drops only smart-inlined imports with preserveModules=%s (#12002)',
    async (preserveModules) => {
      const build = await rolldown({
        input: [
          'virtual:logical',
          'virtual:branch',
          'virtual:namespace',
          'virtual:prop',
          'virtual:mixed',
          'virtual:ns-mixed',
        ],
        plugins: [fixturePlugin],
      });
      const chunks = getOutputChunk(await build.generate({ preserveModules, minify: false }));
      await build.close();

      const entry = (name: string) =>
        chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:' + name)!;
      const shared = chunks.find((chunk) => chunk.moduleIds.includes('\0virtual:foo'))!;
      for (const name of ['logical', 'branch', 'namespace', 'prop']) {
        expect(entry(name).imports).toEqual([]);
        expect(entry(name).code).toContain('shared-constant');
      }
      for (const name of ['mixed', 'ns-mixed']) {
        expect(entry(name).imports).toEqual([shared.fileName]);
      }
    },
  );

  test.each([false, true])(
    'omits a constant chunk with only inlined reads, preserveModules=%s (#12002)',
    async (preserveModules) => {
      const build = await rolldown({
        input: ['virtual:logical', 'virtual:namespace', 'virtual:tiny'],
        plugins: [fixturePlugin],
      });
      const chunks = getOutputChunk(await build.generate({ preserveModules, minify: true }));
      await build.close();

      expect(chunks).toHaveLength(3);
      for (const chunk of chunks) {
        expect(chunk.isEntry).toBe(true);
        expect(chunk.imports).toEqual([]);
      }
    },
  );

  test('drops smart-inlined import in single-entry preserveModules build (#12002)', async () => {
    const build = await rolldown({
      input: 'virtual:index',
      plugins: [fixturePlugin],
    });
    const chunks = getOutputChunk(await build.generate({ preserveModules: true }));
    await build.close();

    const byModule = (name: string) =>
      chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:' + name)!;
    const shared = byModule('foo');
    expect(byModule('logical').imports).toEqual([]);
    expect(byModule('logical').code).toContain('shared-constant');
    expect(byModule('main').imports).toEqual([shared.fileName]);
  });

  test('still drops smart-inlined import through this.resolve() forwarding (#12002)', async () => {
    const build = await rolldown({
      input: ['virtual:logical', 'virtual:main'],
      plugins: [
        {
          name: 'alias-forward',
          async resolveId(source, importer) {
            if (source === 'virtual:foo') {
              return this.resolve(source, importer, { skipSelf: true });
            }
          },
        },
        fixturePlugin,
      ],
    });
    const chunks = getOutputChunk(await build.generate());
    await build.close();

    const logical = chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:logical')!;
    expect(logical.imports).toEqual([]);
    expect(logical.code).toContain('shared-constant');
  });

  test('still drops smart-inlined import with treeshake.moduleSideEffects: false (#12002)', async () => {
    const build = await rolldown({
      input: ['virtual:logical', 'virtual:main'],
      treeshake: { moduleSideEffects: false },
      plugins: [fixturePlugin],
    });
    const chunks = getOutputChunk(await build.generate());
    await build.close();

    const logical = chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:logical')!;
    expect(logical.imports).toEqual([]);
    expect(logical.code).toContain('shared-constant');
  });

  test('keeps side-effectful constant module imported through smart-inlined read', async () => {
    const build = await rolldown({
      input: ['virtual:effectful-logical', 'virtual:effectful-main'],
      plugins: [fixturePlugin],
    });
    const chunks = getOutputChunk(await build.generate());
    await build.close();

    const logical = chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:effectful-logical')!;
    const shared = chunks.find((chunk) => chunk.moduleIds.includes('\0virtual:effectful'))!;
    expect(logical.imports).toEqual([shared.fileName]);
  });

  test('keeps single-entry CSS module in chunk.modules (#12231)', async () => {
    const build = await rolldown({
      input: 'entry.js',
      plugins: [
        {
          name: 'css-module-like',
          resolveId: (id) => (id === 'entry.js' || id === 'a.module.css' ? id : null),
          load(id) {
            if (id === 'entry.js') {
              return `import * as a from 'a.module.css'\nconst on = Math.random() > 0.5\nconsole.log(on && a.active)`;
            }
            if (id === 'a.module.css') {
              return {
                code: `export const active = '_active_x'\nexport default { active }`,
                moduleType: 'js',
                moduleSideEffects: false,
              };
            }
          },
        },
      ],
    });
    const chunks = getOutputChunk(await build.generate());
    await build.close();

    expect(chunks[0].moduleIds).toContain('a.module.css');
  });

  test.each(['resolveId', 'load', 'transform', 'getModuleInfo'] as const)(
    'keeps plugin moduleSideEffects: false module reachable via %s (#12231)',
    async (via) => {
      const build = await rolldown({
        input: ['virtual:logical', 'virtual:namespace', 'virtual:main'],
        plugins: [
          {
            ...fixturePlugin,
            resolveId(id) {
              if (via === 'resolveId' && id === 'virtual:foo') {
                return { id: '\0' + id, moduleSideEffects: false };
              }
              if (id.startsWith('virtual:')) return '\0' + id;
            },
            load(id) {
              if (via === 'load' && id === '\0virtual:foo') {
                return { code: `export const X = 'shared-constant';`, moduleSideEffects: false };
              }
              return (fixturePlugin.load as (id: string) => string | undefined)(id);
            },
            transform(_, id) {
              if (via === 'transform' && id === '\0virtual:foo') {
                return { moduleSideEffects: false };
              }
            },
            moduleParsed(info) {
              if (via === 'getModuleInfo' && info.id === '\0virtual:foo') {
                this.getModuleInfo(info.id)!.moduleSideEffects = false;
              }
            },
          },
        ],
      });
      const chunks = getOutputChunk(await build.generate());
      await build.close();

      const logical = chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:logical')!;
      const namespace = chunks.find((chunk) => chunk.facadeModuleId === '\0virtual:namespace')!;
      const shared = chunks.find((chunk) => chunk.moduleIds.includes('\0virtual:foo'))!;
      expect(shared.modules).toHaveProperty('\0virtual:foo');
      expect(logical.imports).toContain(shared.fileName);
      expect(namespace.imports).toContain(shared.fileName);
    },
  );

  test('empty object is treated the same as omitting the option', async () => {
    const omitted = await bundle({ inlineConst: undefined });
    const empty = await bundle({ inlineConst: {} });
    expect(empty).toBe(omitted);
  });

  test('partial config without `mode` defaults to smart, not all', async () => {
    // Per https://github.com/rolldown/rolldown/issues/9244, supplying only
    // `pass` should not silently flip the mode to `all`.
    const partial = await bundle({ inlineConst: { pass: 1 } });
    const explicitSmart = await bundle({ inlineConst: { mode: 'smart', pass: 1 } });
    expect(partial).toBe(explicitSmart);
  });
});
