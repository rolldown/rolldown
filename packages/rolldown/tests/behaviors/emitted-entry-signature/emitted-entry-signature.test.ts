import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { rolldown } from 'rolldown';
import { describe, expect, test } from 'vitest';
import { getOutputChunk } from '../../src/utils';

async function writeFiles(root: string, files: Record<string, string>) {
  for (const [rel, content] of Object.entries(files)) {
    const abs = path.join(root, rel);
    await mkdir(path.dirname(abs), { recursive: true });
    await writeFile(abs, content);
  }
}

const cwd = import.meta.dirname;
const selection = path.join(cwd, 'selection.mjs');

function check(appFile: string, publicFile: string, mode: string) {
  execFileSync(process.execPath, [path.join(cwd, 'check.mjs'), appFile, publicFile, mode], {
    encoding: 'utf8',
  });
}

test('the unbundled selection entry exposes live aliases', () => {
  check(path.join(cwd, 'app.mjs'), selection, 'internal');
});

describe.each([
  { mode: 'internal', input: 'app.mjs' },
  { mode: 'public-only', input: 'store.mjs' },
])('emitted allow-extension entry ($mode)', ({ mode, input }) => {
  test.each(['es', 'cjs'] as const)('keeps its public aliases in %s', async (format) => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-selection-'));
    let referenceId: string;
    let publicFile: string | undefined;
    try {
      await using bundle = await rolldown({
        cwd,
        input,
        plugins: [
          {
            name: 'publish-selection',
            buildStart() {
              referenceId = this.emitFile({
                type: 'chunk',
                id: './selection.mjs',
                preserveSignature: 'allow-extension',
              });
            },
            generateBundle() {
              publicFile = this.getFileName(referenceId);
            },
          },
        ],
      });
      const ext = format === 'es' ? 'mjs' : 'cjs';
      const chunks = getOutputChunk(
        await bundle.write({
          dir,
          format,
          entryFileNames: `[name]-[hash].${ext}`,
          chunkFileNames: `[name]-[hash].${ext}`,
          codeSplitting: {
            includeDependenciesRecursively: false,
            groups: [{ name: 'views', test: /[\\/]selection\.mjs$/ }],
          },
        }),
      );
      const app = chunks.find((chunk) => path.basename(chunk.facadeModuleId ?? '') === input)!;
      const published = chunks.find((chunk) => chunk.fileName === publicFile);
      expect.soft(published, `getFileName() returned ${publicFile}`).toBeDefined();
      // Check the signature independently when getFileName() points to a missing file.
      const provider =
        published ??
        chunks.find((chunk) => path.basename(chunk.facadeModuleId ?? '') === 'selection.mjs') ??
        chunks.find((chunk) => chunk.moduleIds.some((id) => path.basename(id) === 'selection.mjs'));
      expect(provider).toBeDefined();
      check(path.join(dir, app.fileName), path.join(dir, provider!.fileName), mode);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

describe('kept emitted entry facade regressions', () => {
  const evalJson = (file: string, cwdDir: string, expr: string, esm = false) => {
    const code = esm
      ? `import(${JSON.stringify(pathToFileURL(file).href)}).then((m) => console.log(JSON.stringify(${expr})))`
      : `const m = require(${JSON.stringify(file)}); console.log(JSON.stringify(${expr}));`;
    const out = execFileSync(process.execPath, ['-e', code], { encoding: 'utf8', cwd: cwdDir });
    return JSON.parse(out.trim().split('\n').at(-1)!);
  };

  async function runFixture(
    prefix: string,
    opts: {
      files: Record<string, string>;
      input: string | Record<string, string>;
      emit?: string;
      external?: string[];
      format: 'es' | 'cjs';
      groupTest?: RegExp;
    },
    verify: (ctx: { dir: string; outDir: string; emittedFile?: string }) => void,
  ) {
    const dir = await mkdtemp(path.join(tmpdir(), prefix));
    let refId = '';
    let emittedFile: string | undefined;
    try {
      await writeFiles(dir, opts.files);
      const input =
        typeof opts.input === 'string'
          ? path.join(dir, opts.input)
          : Object.fromEntries(Object.entries(opts.input).map(([k, v]) => [k, path.join(dir, v)]));
      await using bundle = await rolldown({
        input,
        external: opts.external,
        plugins: opts.emit
          ? [
              {
                name: 'emit-entry',
                buildStart() {
                  refId = this.emitFile({
                    type: 'chunk',
                    id: path.join(dir, opts.emit!),
                    preserveSignature: 'allow-extension',
                  });
                },
                generateBundle() {
                  emittedFile = this.getFileName(refId);
                },
              },
            ]
          : [],
      });
      const ext = opts.format === 'es' ? 'mjs' : 'cjs';
      const outDir = path.join(dir, 'out');
      await bundle.write({
        dir: outDir,
        format: opts.format,
        entryFileNames: `[name].${ext}`,
        chunkFileNames: `[name]-[hash].${ext}`,
        ...(opts.groupTest && {
          codeSplitting: {
            includeDependenciesRecursively: false,
            groups: [{ name: 'group', test: opts.groupTest }],
          },
        }),
      });
      verify({ dir, outDir, emittedFile });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }

  test.each(['es', 'cjs'] as const)(
    'orders host chunk before cyclic re-export chunk in %s',
    async (format) => {
      await runFixture(
        'rolldown-facade-cycle-',
        {
          format,
          input: 'src/main.js',
          emit: 'src/seg.js',
          groupTest: /[\\/](seg|b)\.js$/,
          files: {
            'src/seg.js': `export { a } from './a.js';\nexport { b as s_b } from './b.js';\nconsole.log('seg');\n`,
            'src/a.js': `import { b } from './b.js';\nconsole.log('a');\nexport const a = 'a';\nexport function useB() { return b; }\n`,
            'src/b.js': `import { c } from './c.cjs';\nconsole.log('b');\nexport const b = 'b' + c;\n`,
            'src/c.cjs': `console.log('c');\nexports.c = 'c';\n`,
            'src/main.js': `import { s_b } from './seg.js';\nconsole.log('main', s_b);\n`,
          },
        },
        ({ dir, outDir, emittedFile }) => {
          expect(emittedFile).toBeDefined();
          expect(
            evalJson(
              path.join(outDir, emittedFile!),
              dir,
              '{ a: m.a, s_b: m.s_b }',
              format === 'es',
            ),
          ).toStrictEqual({ a: 'a', s_b: 'bc' });
        },
      );
    },
  );

  test('applies __toESM for external namespace re-exports on kept CJS facades and transitive export *', async () => {
    await runFixture(
      'rolldown-facade-ext-ns-',
      {
        format: 'cjs',
        input: {
          main: 'src/main.js',
          starEntry: 'src/star-entry.js',
          starOther: 'src/star-other.js',
        },
        emit: 'src/seg.mjs',
        external: ['ext'],
        groupTest: /[\\/]seg\.mjs$/,
        files: {
          'src/seg.mjs': `export * as ns from 'ext';\nexport { a } from './a.js';\n`,
          'src/a.js': `export const a = 'a';\n`,
          'src/main.js': `import d from 'ext';\nexport { a } from './a.js';\nexport { d };\n`,
          'src/star-entry.js': `export * from './reexport.js';\n`,
          'src/star-other.js': `export * from './reexport.js';\n`,
          'src/reexport.js': `export * as ns from 'ext';\nconsole.log('reexport');\n`,
          'node_modules/ext/index.js': `Object.defineProperty(exports, '__esModule', { value: true });\nexports.default = 'inner';\nexports.x = 'x';\n`,
          'node_modules/ext/package.json': `{"name":"ext","main":"index.js","type":"commonjs"}\n`,
        },
      },
      ({ dir, outDir, emittedFile }) => {
        expect(
          evalJson(
            path.join(outDir, emittedFile!),
            dir,
            '{ a: m.a, keys: Object.keys(m.ns).sort(), def: m.ns.default }',
          ),
        ).toStrictEqual({ a: 'a', keys: ['default', 'x'], def: { default: 'inner', x: 'x' } });
        expect(evalJson(path.join(outDir, 'main.cjs'), dir, '{ a: m.a, d: m.d }')).toStrictEqual({
          a: 'a',
          d: 'inner',
        });
        expect(
          evalJson(
            path.join(outDir, 'starEntry.cjs'),
            dir,
            '{ keys: Object.keys(m.ns).sort(), def: m.ns.default }',
          ),
        ).toStrictEqual({ keys: ['default', 'x'], def: 'inner' });
      },
    );
  });

  test.each([
    {
      name: 'direct namespace re-export',
      groupTest: /[\\/]seg\.js$/,
      files: {
        'src/seg.js': `export * as ns from 'ext';\nexport { a } from './a.js';\n`,
      } as Record<string, string>,
    },
    {
      name: 'side-effectful bridge namespace re-export',
      groupTest: /[\\/](seg\.js|bridge\.mjs)$/,
      files: {
        'src/seg.js': `export * from './bridge.mjs';\nexport { a } from './a.js';\n`,
        'src/bridge.mjs': `export * as ns from 'ext';\nconsole.log('bridge');\n`,
      },
    },
    {
      name: 'named-only host read with direct namespace re-export',
      groupTest: /[\\/]seg\.js$/,
      files: {
        'src/seg.js': `import { x } from 'ext';\nexport * as ns from 'ext';\nexport { a } from './a.js';\nglobalThis.__hostX = x;\n`,
      } as Record<string, string>,
      extraExpr: ', hostX: globalThis.__hostX',
      extraExpected: { hostX: 'x' },
    },
    {
      name: 'named-only bridge host read with namespace re-export',
      groupTest: /[\\/](seg\.js|bridge\.mjs)$/,
      files: {
        'src/seg.js': `export * from './bridge.mjs';\nexport { a } from './a.js';\n`,
        'src/bridge.mjs': `import { x } from 'ext';\nexport * as ns from 'ext';\nglobalThis.__hostX = x;\n`,
      } as Record<string, string>,
      extraExpr: ', hostX: globalThis.__hostX',
      extraExpected: { hostX: 'x' },
    },
  ])(
    'wraps re-export-only external namespace once ($name)',
    async ({ groupTest, files, extraExpr = '', extraExpected = {} }) => {
      await runFixture(
        'rolldown-facade-ns-proxy-',
        {
          format: 'cjs',
          input: 'src/main.js',
          emit: 'src/seg.js',
          external: ['ext'],
          groupTest,
          files: {
            'src/a.js': `export const a = 'a';\n`,
            'src/main.js': `export { a } from './a.js';\n`,
            'node_modules/ext/index.js': `let walks = 0;\nexports.x = 'x';\nmodule.exports = new Proxy(exports, { ownKeys(t) { if (++walks === 2) throw Error('enumerated twice'); return Reflect.ownKeys(t); } });\n`,
            'node_modules/ext/package.json': `{"name":"ext","main":"index.js","type":"commonjs"}\n`,
            ...files,
          },
        },
        ({ dir, outDir, emittedFile }) => {
          expect(
            evalJson(
              path.join(outDir, emittedFile!),
              dir,
              `{ a: m.a, x: m.ns.x, defSame: m.ns.default === require("ext")${extraExpr} }`,
            ),
          ).toStrictEqual({ a: 'a', x: 'x', defSame: true, ...extraExpected });
        },
      );
    },
  );

  test('preserves source interop mode and identity for re-exported external defaults and namespaces in CJS', async () => {
    await runFixture(
      'rolldown-ext-interop-origin-',
      {
        format: 'cjs',
        input: {
          forward: 'src/forward.mjs',
          reverse: 'src/reverse.js',
          member: 'src/member.mjs',
        },
        external: ['ext'],
        files: {
          'src/bridge.js': `import d from 'ext';\nimport * as ns from 'ext';\nexport { d, ns };\nexport const observed = d;\nexport function capture() { return ns; }\n`,
          'src/mid.mjs': `import { ns } from './bridge.js';\nexport { ns };\n`,
          'src/bridge.mjs': `import d from 'ext';\nimport * as ns from 'ext';\nexport { d, ns };\nexport const observed = d;\nexport function capture() { return ns; }\n`,
          'src/member-bridge.mjs': `import * as ns from 'ext';\nexport { ns };\n`,
          'src/forward.mjs': `import * as nodeNs from 'ext';\nexport * as directNs from 'ext';\nexport function readNode() { return nodeNs.default; }\nexport { d, observed, ns, capture } from './bridge.js';\nexport { ns as chainedNs } from './mid.mjs';\n`,
          'src/reverse.js': `import * as plainNs from 'ext';\nexport * as directNs from 'ext';\nexport function readPlain() { return plainNs.default; }\nexport { d, observed, ns, capture } from './bridge.mjs';\n`,
          'src/member.mjs': `import * as memberBridge from './member-bridge.mjs';\nexport const value = memberBridge.ns;\n`,
          'node_modules/ext/index.js': `Object.defineProperty(exports, '__esModule', { value: true });\nexports.default = 'inner';\nexports.x = 'x';\n`,
          'node_modules/ext/package.json': `{"name":"ext","main":"index.js","type":"commonjs"}\n`,
        },
      },
      ({ dir, outDir }) => {
        expect(
          evalJson(
            path.join(outDir, 'forward.cjs'),
            dir,
            '{ d: m.d, eq: m.d === m.observed, sameNs: m.ns === m.capture(), sameChained: m.chainedNs === m.capture(), nsDef: m.ns.default, directDef: m.directNs.default, readNode: m.readNode() }',
          ),
        ).toStrictEqual({
          d: 'inner',
          eq: true,
          sameNs: true,
          sameChained: true,
          nsDef: 'inner',
          directDef: { default: 'inner', x: 'x' },
          readNode: { default: 'inner', x: 'x' },
        });
        expect(
          evalJson(
            path.join(outDir, 'reverse.cjs'),
            dir,
            '{ d: m.d, eq: m.d === m.observed, sameNs: m.ns === m.capture(), nsDef: m.ns.default, directDef: m.directNs.default, readPlain: m.readPlain() }',
          ),
        ).toStrictEqual({
          d: { default: 'inner', x: 'x' },
          eq: true,
          sameNs: true,
          nsDef: { default: 'inner', x: 'x' },
          directDef: 'inner',
          readPlain: 'inner',
        });
        expect(
          evalJson(
            path.join(outDir, 'member.cjs'),
            dir,
            '{ defSame: m.value.default === require("ext"), x: m.value.x }',
          ),
        ).toStrictEqual({ defSame: true, x: 'x' });
      },
    );
  });
});
