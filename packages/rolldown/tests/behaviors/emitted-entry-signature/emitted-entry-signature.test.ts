import { execFileSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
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
      emit?: string | string[];
      external?: string[];
      format: 'es' | 'cjs';
      groupTest?: RegExp;
      groups?: { name: string; test: RegExp }[];
    },
    verify: (ctx: {
      dir: string;
      outDir: string;
      emittedFile?: string;
      emittedFiles: string[];
    }) => void,
  ) {
    const dir = await mkdtemp(path.join(tmpdir(), prefix));
    const emitList = opts.emit ? (Array.isArray(opts.emit) ? opts.emit : [opts.emit]) : [];
    let refIds: string[] = [];
    let emittedFiles: string[] = [];
    try {
      await writeFiles(dir, opts.files);
      const input =
        typeof opts.input === 'string'
          ? path.join(dir, opts.input)
          : Object.fromEntries(Object.entries(opts.input).map(([k, v]) => [k, path.join(dir, v)]));
      await using bundle = await rolldown({
        input,
        external: opts.external,
        plugins: emitList.length
          ? [
              {
                name: 'emit-entry',
                buildStart() {
                  refIds = emitList.map((id) =>
                    this.emitFile({
                      type: 'chunk',
                      id: path.join(dir, id),
                      preserveSignature: 'allow-extension',
                    }),
                  );
                },
                generateBundle() {
                  emittedFiles = refIds.map((id) => this.getFileName(id));
                },
              },
            ]
          : [],
      });
      const ext = opts.format === 'es' ? 'mjs' : 'cjs';
      const outDir = path.join(dir, 'out');
      const groups =
        opts.groups ?? (opts.groupTest ? [{ name: 'group', test: opts.groupTest }] : undefined);
      await bundle.write({
        dir: outDir,
        format: opts.format,
        entryFileNames: `[name].${ext}`,
        chunkFileNames: `[name]-[hash].${ext}`,
        ...(groups && {
          codeSplitting: { includeDependenciesRecursively: false, groups },
        }),
      });
      verify({ dir, outDir, emittedFile: emittedFiles[0], emittedFiles });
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

  test('preserves bridge interop mode on kept CJS facades in mixed .mjs/.js groups', async () => {
    await runFixture(
      'rolldown-facade-default-mixed-',
      {
        format: 'cjs',
        input: 'src/main.js',
        emit: ['src/forward.mjs', 'src/reverse.js'],
        external: ['ext'],
        groups: [
          { name: 'forward-group', test: /[\\/](forward\.mjs|bridge\.js)$/ },
          { name: 'reverse-group', test: /[\\/](reverse\.js|bridge\.mjs)$/ },
        ],
        files: {
          'src/a.js': `export const a = 'a';\n`,
          'src/main.js': `export { a } from './a.js';\n`,
          'src/bridge.js': `import d from 'ext';\nexport { d };\nexport const observed = d;\n`,
          'src/bridge.mjs': `import d from 'ext';\nexport { d };\nexport const observed = d;\n`,
          'src/forward.mjs': `export * as ns from 'ext';\nexport { a } from './a.js';\nexport { d, observed } from './bridge.js';\n`,
          'src/reverse.js': `export * as ns from 'ext';\nexport { a } from './a.js';\nexport { d, observed } from './bridge.mjs';\n`,
          'node_modules/ext/index.js': `Object.defineProperty(exports, '__esModule', { value: true });\nexports.default = 'inner';\nexports.x = 'x';\n`,
          'node_modules/ext/package.json': `{"name":"ext","main":"index.js","type":"commonjs"}\n`,
        },
      },
      ({ dir, outDir, emittedFiles: [forwardFile, reverseFile] }) => {
        expect(
          evalJson(
            path.join(outDir, forwardFile),
            dir,
            '{ d: m.d, eq: m.d === m.observed, nsDef: m.ns.default }',
          ),
        ).toStrictEqual({ d: 'inner', eq: true, nsDef: { default: 'inner', x: 'x' } });
        expect(
          evalJson(
            path.join(outDir, reverseFile),
            dir,
            '{ d: m.d, eq: m.d === m.observed, nsDef: m.ns.default }',
          ),
        ).toStrictEqual({ d: { default: 'inner', x: 'x' }, eq: true, nsDef: 'inner' });
      },
    );
  });

  test('does not emit __toESM on kept CJS facade that only re-exports named external bindings', async () => {
    await runFixture(
      'rolldown-facade-named-only-ext-',
      {
        format: 'cjs',
        input: 'src/main.js',
        emit: 'src/seg.js',
        external: ['ext'],
        groupTest: /[\\/]seg\.js$/,
        files: {
          'src/a.js': `export const a = 'a';\n`,
          'src/main.js': `export { a } from './a.js';\n`,
          'src/seg.js': `import d from 'ext';\nexport { x } from 'ext';\nexport { a } from './a.js';\nconsole.log('seg', d.x);\n`,
          'node_modules/ext/index.js': `let walks = 0;\nexports.x = 'x';\nmodule.exports = new Proxy(exports, { ownKeys(target) { if (++walks === 2) throw new Error('enumerated twice'); return Reflect.ownKeys(target); } });\n`,
          'node_modules/ext/package.json': `{"name":"ext","main":"index.js","type":"commonjs"}\n`,
        },
      },
      ({ dir, outDir, emittedFile }) => {
        expect(evalJson(path.join(outDir, emittedFile!), dir, '{ a: m.a, x: m.x }')).toStrictEqual({
          a: 'a',
          x: 'x',
        });
      },
    );
  });
});

function loadExternalStarNamespace(file: string): {
  left: unknown;
  right: unknown;
  hasThen: boolean;
} {
  const stdout = execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `import { pathToFileURL } from 'node:url';
const mod = await import(pathToFileURL(process.argv[1]).href);
console.log(JSON.stringify({
  left: mod.namespace.left,
  right: mod.namespace.right,
  hasThen: 'then' in mod.namespace,
}));`,
      file,
    ],
    { encoding: 'utf8' },
  );
  return JSON.parse(stdout);
}

describe('external star namespace aggregation', () => {
  test('keeps output.file builds to a single ESM chunk', async () => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-star-file-'));
    try {
      await writeFiles(dir, {
        'src/app.mjs': `import * as namespace from './segment.mjs';\nexport { namespace };\n`,
        'src/segment.mjs': `export * from 'left';\nexport * from 'right';\n`,
        'out/left.mjs': `export const left = 1;\n`,
        'out/right.mjs': `export const right = 2;\n`,
      });
      await using bundle = await rolldown({
        input: path.join(dir, 'src/app.mjs'),
        external: ['left', 'right'],
      });
      const outFile = path.join(dir, 'out/bundle.mjs');
      const chunks = getOutputChunk(
        await bundle.write({
          file: outFile,
          format: 'es',
          paths: { left: './left.mjs', right: './right.mjs' },
        }),
      );
      expect(chunks.map((chunk) => chunk.fileName)).toStrictEqual(['bundle.mjs']);
      expect(loadExternalStarNamespace(outFile)).toStrictEqual({
        left: 1,
        right: 2,
        hasThen: false,
      });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test('does not emit an external-star chunk under preserveModules', async () => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-star-preserve-'));
    try {
      await writeFiles(dir, {
        'src/app.mjs': `import * as namespace from './segment.mjs';\nexport { namespace };\n`,
        'src/segment.mjs': `export * from 'left';\nexport * from 'right';\n`,
        'out/left.mjs': `export const left = 1;\n`,
        'out/right.mjs': `export const right = 2;\n`,
      });
      await using bundle = await rolldown({
        input: path.join(dir, 'src/app.mjs'),
        external: ['left', 'right'],
      });
      const outDir = path.join(dir, 'out');
      const chunks = getOutputChunk(
        await bundle.write({
          dir: outDir,
          format: 'es',
          preserveModules: true,
          entryFileNames: '[name].mjs',
          paths: { left: './left.mjs', right: './right.mjs' },
        }),
      );
      expect(chunks.some((chunk) => chunk.fileName.includes('external-star'))).toBe(false);
      expect(loadExternalStarNamespace(path.join(outDir, 'app.mjs'))).toStrictEqual({
        left: 1,
        right: 2,
        hasThen: false,
      });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test.each(['output-paths', 'relative-external'] as const)(
    'rebases relative external targets across output directories (%s)',
    async (mode) => {
      const dir = await mkdtemp(path.join(tmpdir(), `rolldown-ext-star-${mode}-`));
      try {
        await writeFiles(dir, {
          'src/app.mjs': `import * as namespace from './seg-root.mjs';\nexport { namespace };\n`,
          'src/seg-root.mjs': `export * from 'left';\nexport * from 'right';\n`,
          'src/sub/nested.mjs': `import * as namespace from './seg-nested.mjs';\nexport { namespace };\n`,
          'src/sub/seg-nested.mjs': `export * from 'left';\nexport * from 'right';\n`,
          'out/left.mjs': `export const left = 'root-left';\nexport const then = 'left';\n`,
          'out/right.mjs': `export const right = 'root-right';\nexport const then = 'right';\n`,
          'out/sub/left.mjs': `export const left = 'sub-left';\nexport const then = 'left';\n`,
          'out/sub/right.mjs': `export const right = 'sub-right';\nexport const then = 'right';\n`,
        });
        const renderChunkImports: Array<{
          fileName: string;
          emitted: string[];
          imports: string[];
        }> = [];
        await using bundle = await rolldown({
          input: {
            app: path.join(dir, 'src/app.mjs'),
            'sub/nested': path.join(dir, 'src/sub/nested.mjs'),
          },
          external: mode === 'output-paths' ? ['left', 'right'] : undefined,
          plugins: [
            {
              name: 'observe-imports',
              renderChunk(code, chunk) {
                if (chunk.fileName.startsWith('chunks/external-star')) {
                  renderChunkImports.push({
                    fileName: chunk.fileName,
                    emitted: [...code.matchAll(/export \* from "([^"]+)"/g)].map((m) => m[1]),
                    imports: [...chunk.imports],
                  });
                }
              },
            },
            ...(mode === 'relative-external'
              ? [
                  {
                    name: 'relative-external',
                    resolveId(id: string) {
                      if (id === 'left' || id === 'right') {
                        return { id: `./${id}.mjs`, external: true };
                      }
                    },
                  },
                ]
              : []),
          ],
        });
        const outDir = path.join(dir, 'out');
        const chunks = getOutputChunk(
          await bundle.write({
            dir: outDir,
            format: 'es',
            entryFileNames: '[name].mjs',
            chunkFileNames: 'chunks/[name]-[hash].mjs',
            paths:
              mode === 'output-paths' ? { left: './left.mjs', right: './right.mjs' } : undefined,
          }),
        );
        const helpers = chunks.filter((chunk) => chunk.fileName.startsWith('chunks/external-star'));
        expect(helpers).toHaveLength(2);
        expect(renderChunkImports).toHaveLength(2);
        for (const observed of renderChunkImports) {
          expect(observed.imports).toStrictEqual(observed.emitted);
        }
        for (const helper of helpers) {
          expect(helper.imports).toHaveLength(2);
          for (const spec of helper.imports) {
            const target = fileURLToPath(
              new URL(spec, pathToFileURL(path.join(outDir, helper.fileName))),
            );
            expect(existsSync(target), `${helper.fileName} -> ${spec}`).toBe(true);
          }
        }
        expect(loadExternalStarNamespace(path.join(outDir, 'app.mjs'))).toStrictEqual({
          left: 'root-left',
          right: 'root-right',
          hasThen: false,
        });
        expect(loadExternalStarNamespace(path.join(outDir, 'sub/nested.mjs'))).toStrictEqual({
          left: 'sub-left',
          right: 'sub-right',
          hasThen: false,
        });
      } finally {
        await rm(dir, { recursive: true, force: true });
      }
    },
  );

  test('preserves encoded URL dot segments when rebasing relative output.paths', async () => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-star-dot-'));
    try {
      await writeFiles(dir, {
        'src/app.mjs': `import * as namespace from './segment.mjs';\nexport { namespace };\n`,
        'src/segment.mjs': `export * from 'left';\nexport * from 'right';\n`,
        'out/left.mjs': `export const left = 1;\nexport const then = 'left';\n`,
        'out/entry/left.mjs': `export const left = 99;\nexport const then = 'decoy';\n`,
        'out/entry/right.mjs': `export const right = 2;\nexport const then = 'right';\n`,
      });
      await using bundle = await rolldown({
        input: path.join(dir, 'src/app.mjs'),
        external: ['left', 'right'],
      });
      const outDir = path.join(dir, 'out');
      const chunks = getOutputChunk(
        await bundle.write({
          dir: outDir,
          format: 'es',
          entryFileNames: 'entry/[name].mjs',
          chunkFileNames: 'chunks/[name]-[hash].mjs',
          paths: { left: './%2e/../left.mjs', right: './right.mjs' },
        }),
      );
      const helper = chunks.find((chunk) => chunk.fileName.startsWith('chunks/external-star'))!;
      expect(helper).toBeDefined();
      expect(
        helper.imports.map((spec) =>
          fileURLToPath(new URL(spec, pathToFileURL(path.join(outDir, helper.fileName)))),
        ),
      ).toStrictEqual([path.join(outDir, 'left.mjs'), path.join(outDir, 'entry/right.mjs')]);
      expect(loadExternalStarNamespace(path.join(outDir, 'entry/app.mjs'))).toStrictEqual({
        left: 1,
        right: 2,
        hasThen: false,
      });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test('shares a single external-star helper for absolute output.paths mappings', async () => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-star-abs-'));
    try {
      await writeFiles(dir, {
        'ext/left.mjs': `export const left = 1;\nexport const then = 'left';\n`,
        'ext/right.mjs': `export const right = 2;\nexport const then = 'right';\n`,
        'src/app-0.mjs': `import * as namespace from './seg-0.mjs';\nexport { namespace };\n`,
        'src/seg-0.mjs': `export * from 'left';\nexport * from 'right';\n`,
        'src/app-1.mjs': `import * as namespace from './seg-1.mjs';\nexport { namespace };\n`,
        'src/seg-1.mjs': `export * from 'left';\nexport * from 'right';\n`,
        'src/app-2.mjs': `import * as namespace from './seg-2.mjs';\nexport { namespace };\n`,
        'src/seg-2.mjs': `export * from 'left';\nexport * from 'right';\n`,
      });
      await using bundle = await rolldown({
        input: {
          'app-0': path.join(dir, 'src/app-0.mjs'),
          'app-1': path.join(dir, 'src/app-1.mjs'),
          'app-2': path.join(dir, 'src/app-2.mjs'),
        },
        external: ['left', 'right'],
      });
      const outDir = path.join(dir, 'out');
      const chunks = getOutputChunk(
        await bundle.write({
          dir: outDir,
          format: 'es',
          entryFileNames: '[name].mjs',
          chunkFileNames: 'chunks/[name]-[hash].mjs',
          paths: {
            left: pathToFileURL(path.join(dir, 'ext/left.mjs')).href,
            right: pathToFileURL(path.join(dir, 'ext/right.mjs')).href,
          },
        }),
      );
      expect(
        chunks.filter((chunk) => chunk.fileName.startsWith('chunks/external-star')),
      ).toHaveLength(1);
      expect(loadExternalStarNamespace(path.join(outDir, 'app-0.mjs'))).toStrictEqual({
        left: 1,
        right: 2,
        hasThen: false,
      });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test('finalizes hashes in rebased external import metadata when entry directory uses [hash]', async () => {
    const dir = await mkdtemp(path.join(tmpdir(), 'rolldown-ext-star-hash-dir-'));
    try {
      await writeFiles(dir, {
        'src/app.mjs': `import * as namespace from './segment.mjs';\nexport { namespace };\n`,
        'src/segment.mjs': `export * from 'left';\nexport * from 'right';\n`,
      });
      const generateBundleObserved: Array<{
        fileName: string;
        emitted: string[];
        imports: string[];
      }> = [];
      await using bundle = await rolldown({
        input: path.join(dir, 'src/app.mjs'),
        external: ['left', 'right'],
        plugins: [
          {
            name: 'observe-generate-bundle',
            generateBundle(_options, outputBundle) {
              for (const item of Object.values(outputBundle)) {
                if (item.type === 'chunk' && item.fileName.startsWith('chunks/external-star')) {
                  generateBundleObserved.push({
                    fileName: item.fileName,
                    emitted: [...item.code.matchAll(/export \* from "([^"]+)"/g)].map((m) => m[1]),
                    imports: [...item.imports],
                  });
                }
              }
            },
          },
        ],
      });
      const outDir = path.join(dir, 'out');
      const chunks = getOutputChunk(
        await bundle.write({
          dir: outDir,
          format: 'es',
          entryFileNames: 'entries/[hash]/[name].mjs',
          chunkFileNames: 'chunks/[name]-[hash].mjs',
          paths: { left: './left.mjs', right: './right.mjs' },
        }),
      );
      const entry = chunks.find((chunk) => chunk.isEntry)!;
      const helper = chunks.find((chunk) => chunk.fileName.startsWith('chunks/external-star'))!;
      expect(entry).toBeDefined();
      expect(helper).toBeDefined();
      const entryDir = path.dirname(path.join(outDir, entry.fileName));
      await writeFiles(entryDir, {
        'left.mjs': `export const left = 1;\nexport const then = 'left';\n`,
        'right.mjs': `export const right = 2;\nexport const then = 'right';\n`,
      });
      expect(generateBundleObserved).toHaveLength(1);
      expect(generateBundleObserved[0].imports).toStrictEqual(generateBundleObserved[0].emitted);
      expect(helper.imports).toStrictEqual(generateBundleObserved[0].emitted);
      expect(helper.imports.some((spec) => spec.includes('!~{'))).toBe(false);
      for (const spec of helper.imports) {
        const target = fileURLToPath(
          new URL(spec, pathToFileURL(path.join(outDir, helper.fileName))),
        );
        expect(existsSync(target), `${helper.fileName} -> ${spec}`).toBe(true);
      }
      expect(loadExternalStarNamespace(path.join(outDir, entry.fileName))).toStrictEqual({
        left: 1,
        right: 2,
        hasThen: false,
      });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});
