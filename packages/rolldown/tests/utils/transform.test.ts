import { execFileSync } from 'node:child_process';
import { pbkdf2 } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import v8 from 'node:v8';
import vm from 'node:vm';
import { isWasiTest } from 'rolldown-tests/utils';
import { transform, transformSync, TsconfigCache } from 'rolldown/utils';
import { expect, describe, it } from 'vitest';
import { loadBinding } from '../src/load-binding';

describe('enhanced transform', () => {
  describe('basic transformation', () => {
    it('should transform TypeScript code', async () => {
      const result = await transform('test.ts', 'const x: number = 1;');
      expect(result.code).toBe('const x = 1;\n');
      expect(result.errors).toHaveLength(0);
    });

    it('should transform TypeScript code sync', () => {
      const result = transformSync('test.ts', 'const x: number = 1;');
      expect(result.code).toBe('const x = 1;\n');
      expect(result.errors).toHaveLength(0);
    });

    it('should generate sourcemap when enabled', async () => {
      const result = await transform('test.ts', 'const x: number = 1;', {
        sourcemap: true,
      });
      expect(result.code).toBe('const x = 1;\n');
      expect(result.map).toBeDefined();
    });

    it('should preserve import defer syntax', async () => {
      const result = await transform(
        'test.js',
        'import defer * as ns from "./dep.js"; ns.value; import.defer("./lazy.js");',
      );
      expect(result.errors).toHaveLength(0);
      expect(result.warnings).toHaveLength(0);
      expect(result.code).toBe(
        'import defer * as ns from "./dep.js";\nns.value;\nimport.defer("./lazy.js");\n',
      );
    });

    it('should preserve import source syntax', async () => {
      const result = await transform('test.js', 'import source wasm from "./dep.wasm"; wasm;');
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('import source wasm from "./dep.wasm";\nwasm;\n');
    });

    // Windows cannot delete a process's working directory.
    it.skipIf(process.platform === 'win32' || isWasiTest)(
      'should not crash after the working directory is deleted',
      () => {
        // Run in a child process so `chdir` doesn't leak into other tests.
        const output = execFileSync(
          process.execPath,
          [
            '--input-type=module',
            '-e',
            /* js */ `
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { transform, transformSync } from 'rolldown/utils';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-deleted-cwd-'));
process.chdir(dir);
// Fill Node's cwd cache, as a long-running dev server already has.
process.cwd();
fs.rmSync(dir, { recursive: true });

const file = path.join(dir, 'test.ts');
const sync = transformSync(file, 'const x: number = 1;');
const async = await transform(file, 'const x: = 1;');
console.log(JSON.stringify({ code: sync.code, errors: async.errors.length }));
             `,
          ],
          { cwd: import.meta.dirname, encoding: 'utf8' },
        );
        expect(JSON.parse(output.trim())).toEqual({ code: 'const x = 1;\n', errors: 1 });
      },
    );
  });

  it('lowers auto-accessors when requested without a target', () => {
    const source = 'class Counter { accessor count = 1 }';
    const result = transformSync('counter.js', source, { decorator: { lower: true } });
    expect(result.errors).toHaveLength(0);
    expect(result.code).not.toContain('accessor count');
    expect(result.code).toContain('get count()');
    expect(transformSync('counter.js', source).code).toContain('accessor count');
  });

  it('lowers standard method decorators when requested', () => {
    const source = 'class Counter { @dec count() { return 1 } }';
    const result = transformSync('counter.js', source, { decorator: { lower: true } });
    expect(result.errors).toHaveLength(0);
    expect(result.code).not.toContain('@dec');
    expect(result.code).toContain('decorateElement');
  });

  describe('decorator metadata (strictNullChecks)', () => {
    const code = `
      function dec(_target: any, _key: string) {}
      class MyClass {
        @dec
        field: string | null = null;
      }
    `;

    it('emits Object for a nullable union by default (strict)', () => {
      const result = transformSync('test.ts', code, {
        decorator: { legacy: true, emitDecoratorMetadata: true },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*Object/);
    });

    it('emits the underlying primitive when strictNullChecks is false', () => {
      const result = transformSync('test.ts', code, {
        decorator: { legacy: true, emitDecoratorMetadata: true, strictNullChecks: false },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*String/);
      expect(result.code).not.toMatch(/design:type",\s*Object/);
    });
  });

  describe('decorator metadata strictNullChecks from tsconfig', () => {
    const code = `
      function dec(_target: any, _key: string) {}
      class MyClass {
        @dec
        field: string | null = null;
      }
    `;

    it('infers strictNullChecks: false from tsconfig (emits the primitive)', () => {
      const result = transformSync('test.ts', code, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
            emitDecoratorMetadata: true,
            strictNullChecks: false,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*String/);
    });

    it('falls back to tsconfig `strict` when strictNullChecks is unset', () => {
      const result = transformSync('test.ts', code, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
            emitDecoratorMetadata: true,
            strict: false,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*String/);
    });

    it('keeps the strict default (Object) when tsconfig sets neither', () => {
      const result = transformSync('test.ts', code, {
        tsconfig: {
          compilerOptions: { experimentalDecorators: true, emitDecoratorMetadata: true },
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*Object/);
    });

    it('explicit transform.decorator.strictNullChecks overrides tsconfig', () => {
      const result = transformSync('test.ts', code, {
        decorator: { legacy: true, emitDecoratorMetadata: true, strictNullChecks: true },
        tsconfig: { compilerOptions: { strictNullChecks: false } },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toMatch(/design:type",\s*Object/);
    });
  });

  describe('tsconfig - raw options', () => {
    it('should use raw tsconfig JSX options', async () => {
      const result = await transform('test.tsx', '<div />', {
        tsconfig: {
          compilerOptions: {
            jsx: 'react-jsx',
            jsxImportSource: 'react',
          },
        },
      });
      expect(result.code).toContain('jsx');
      expect(result.errors).toHaveLength(0);
    });

    it('should use raw tsconfig decorator options', async () => {
      const code = `
        function decorator(target: any) { return target; }
        @decorator
        class MyClass {}
      `;
      const result = await transform('test.ts', code, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
    });

    it('uses legacy decorators from tsconfig with lower enabled', () => {
      const code = 'function dec(target: any) { return target; } @dec class Foo {}';
      const tsconfig = { compilerOptions: { experimentalDecorators: true } };
      const result = transformSync('test.ts', code, { tsconfig, decorator: { lower: true } });
      expect(result.errors).toHaveLength(0);
      expect(result.warnings).toHaveLength(0);
      expect(result.code).toBe(transformSync('test.ts', code, { tsconfig }).code);
    });

    it('should use raw tsconfig target options', async () => {
      const result = await transform('test.ts', 'const x: number = 1;', {
        tsconfig: {
          compilerOptions: {
            target: 'es2015',
          },
        },
      });
      expect(result.code).toBe('const x = 1;\n');
      expect(result.errors).toHaveLength(0);
    });
  });

  describe('tsconfig - auto-discovery', () => {
    const fixtures = path.join(import.meta.dirname, 'fixtures');

    it('should use a tsconfig path', () => {
      // Must be a real absolute path. `/foo` is not absolute on Windows, so
      // oxc_resolver treats it as a virtual module and skips tsconfig.
      const filename = path.resolve('/nonexistent/path/test.ts');
      const code = `class Foo { bar = 'bar' }`;
      const explicitTsconfig = path.join(fixtures, 'tsconfig.json');
      const expected = transformSync(filename, code, {
        target: 'esnext',
        tsconfig: {
          compilerOptions: { useDefineForClassFields: false },
        },
      });
      const result = transformSync(filename, code, {
        target: 'esnext',
        tsconfig: explicitTsconfig,
      });

      expect(result.code).toBe(expected.code);
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths).toStrictEqual([explicitTsconfig]);
    });

    it('should auto-discover tsconfig by default (no tsconfig option)', async () => {
      const result = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
      );
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths.length).toBeGreaterThan(0);
      expect(result.tsconfigFilePaths[0]).toContain('tsconfig.json');
    });

    it('should auto-discover tsconfig by default (no tsconfig option) - sync', () => {
      const result = transformSync(path.join(fixtures, 'test1.ts'), 'export const a: number = 1;');
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths.length).toBeGreaterThan(0);
      expect(result.tsconfigFilePaths[0]).toContain('tsconfig.json');
    });

    it('should auto-discover tsconfig by default with empty options', async () => {
      const result = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        {},
      );
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths.length).toBeGreaterThan(0);
    });

    it('should auto-discover tsconfig with explicit tsconfig: true', async () => {
      const result = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        { tsconfig: true },
      );
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths.length).toBeGreaterThan(0);
      expect(result.tsconfigFilePaths[0]).toContain('tsconfig.json');
    });

    it('should auto-discover tsconfig with explicit tsconfig: true (sync)', () => {
      const result = transformSync(path.join(fixtures, 'test1.ts'), 'export const a: number = 1;', {
        tsconfig: true,
      });
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      expect(result.tsconfigFilePaths.length).toBeGreaterThan(0);
      expect(result.tsconfigFilePaths[0]).toContain('tsconfig.json');
    });

    it('should not report tsconfigFilePaths when using raw tsconfig', async () => {
      const result = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        {
          tsconfig: {
            compilerOptions: {
              target: 'es2015',
            },
          },
        },
      );
      expect(result.code).toBe('export const a = 1;\n');
      expect(result.errors).toHaveLength(0);
      // Raw tsconfig doesn't load from file, so no file paths
      expect(result.tsconfigFilePaths).toHaveLength(0);
    });

    it('should warn about a missing extends target and still use the tsconfig', () => {
      const filename = path.join(fixtures, 'extends-missing', 'test.ts');
      const code = `class Foo { bar = 'bar' }`;
      const expected = transformSync(filename, code, {
        target: 'esnext',
        tsconfig: { compilerOptions: { useDefineForClassFields: false } },
      });
      for (const cache of [undefined, new TsconfigCache()]) {
        const result = transformSync(filename, code, { target: 'esnext' }, cache);
        expect(result.errors).toHaveLength(0);
        expect(result.warnings).toMatchObject([
          { code: 'TSCONFIG_ERROR', message: expect.stringContaining('missing.json') },
        ]);
        expect(result.code).toBe(expected.code);
      }
    });

    it('should report extended tsconfigs after the tsconfig itself', async () => {
      const filename = path.join(fixtures, 'extends', 'test.ts');
      const code = 'const a: number = 1;';
      const expected = [
        path.join(fixtures, 'extends', 'tsconfig.json'),
        path.join(fixtures, 'tsconfig.json'),
      ];

      for (const cache of [undefined, new TsconfigCache()]) {
        for (const result of [
          transformSync(filename, code, { target: 'esnext' }, cache),
          await transform(filename, code, { target: 'esnext' }, cache),
        ]) {
          expect(result.errors).toHaveLength(0);
          expect(result.tsconfigFilePaths).toStrictEqual(expected);
        }
      }
    });
  });

  describe('TsconfigCache', () => {
    const fixtures = path.join(import.meta.dirname, 'fixtures');

    it('should create cache instance', () => {
      const cache = new TsconfigCache();
      expect(cache.size()).toBe(0);
    });

    it('should use cache for multiple transforms', async () => {
      const cache = new TsconfigCache();
      const result1 = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        undefined,
        cache,
      );
      const result2 = await transform(
        path.join(fixtures, 'test2.ts'),
        'export const b: number = 2;',
        undefined,
        cache,
      );
      expect(result1.code).toBe('export const a = 1;\n');
      expect(result2.code).toBe('export const b = 2;\n');
      expect(cache.size()).toBe(1);
      cache.clear();
      expect(cache.size()).toBe(0);
    });

    it('should use cache for sync transforms', () => {
      const cache = new TsconfigCache();
      const result1 = transformSync(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        undefined,
        cache,
      );
      const result2 = transformSync(
        path.join(fixtures, 'test2.ts'),
        'export const b: number = 2;',
        undefined,
        cache,
      );
      expect(result1.code).toBe('export const a = 1;\n');
      expect(result2.code).toBe('export const b = 2;\n');
      expect(cache.size()).toBe(1);
      cache.clear();
      expect(cache.size()).toBe(0);
    });

    it('should produce correct results when transforming same file twice with cache', async () => {
      const cache = new TsconfigCache();
      const result1 = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 1;',
        undefined,
        cache,
      );
      const result2 = await transform(
        path.join(fixtures, 'test1.ts'),
        'export const a: number = 2;',
        undefined,
        cache,
      );
      expect(result1.code).toBe('export const a = 1;\n');
      expect(result2.code).toBe('export const a = 2;\n');
      // Same tsconfig resolved, cache should not grow
      expect(cache.size()).toBe(1);
    });

    it('should reuse the answer when no tsconfig owns the file', () => {
      // A solution-style root whose projects only include `.ts` files, so nothing owns the `.svg`.
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-tsconfig-unowned-'));
      try {
        const write = (file: string, content: unknown) => {
          fs.mkdirSync(path.dirname(path.join(dir, file)), { recursive: true });
          fs.writeFileSync(path.join(dir, file), JSON.stringify(content));
        };
        write('tsconfig.json', {
          files: [],
          include: [],
          references: [{ path: './a' }, { path: './b' }],
        });
        write('a/tsconfig.json', { include: ['src/**/*.ts'] });
        write('b/tsconfig.json', { include: ['src/**/*.ts'] });
        const id = path.join(dir, 'a/src/icon.svg');
        const code = 'export default <svg />;';

        const cache = new TsconfigCache();
        const first = transformSync(id, code, { lang: 'jsx' }, cache);
        expect(first.errors).toHaveLength(0);
        expect(first.tsconfigFilePaths).toHaveLength(0);

        // An unrelated project's tsconfig breaks. The cached "no owner" answer should still be
        // used, rather than discovering again (and re-reading every reference) on each call.
        fs.writeFileSync(path.join(dir, 'b/tsconfig.json'), '{ invalid');
        const second = transformSync(id, code, { lang: 'jsx' }, cache);
        expect(second.errors).toHaveLength(0);
        expect(second.code).toBe(first.code);
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    it.skipIf(isWasiTest)(
      'should survive the cache being collected while a transform is pending',
      async () => {
        // The `transform` wrapper keeps `cache` reachable, so call the binding directly.
        const binding = loadBinding();
        v8.setFlagsFromString('--expose-gc');
        const gc: () => void = vm.runInNewContext('gc');

        // Occupy the libuv thread pool so that the transforms below stay queued.
        const blockers = Array.from({ length: 4 }, () =>
          promisify(pbkdf2)('', '', 500_000, 64, 'sha512'),
        );
        const pending = Array.from({ length: 32 }, () =>
          binding.enhancedTransform(
            path.join(fixtures, 'test1.ts'),
            'export const a: number = 1;',
            { tsconfig: true },
            new binding.TsconfigCache(false),
            false,
          ),
        );
        for (let i = 0; i < 4; i++) {
          gc();
          await new Promise((resolve) => setImmediate(resolve));
        }
        await Promise.all(blockers);

        for (const result of await Promise.all(pending)) {
          expect(result.code).toBe('export const a = 1;\n');
          expect(result.errors).toHaveLength(0);
        }
      },
    );

    it('should report tsconfigFilePaths on cache hits with auto-discovery', async () => {
      const filename = path.join(fixtures, 'test1.ts');
      const code = 'const a: number = 1;';
      const cache = new TsconfigCache();

      transformSync(filename, code, undefined, cache);

      for (const result of [
        transformSync(filename, code, undefined, cache),
        await transform(filename, code, undefined, cache),
      ]) {
        expect(result.tsconfigFilePaths).toStrictEqual([path.join(fixtures, 'tsconfig.json')]);
      }
    });

    it('should report tsconfigFilePaths on cache hits with an explicit tsconfig', () => {
      const filename = path.resolve('/nonexistent/path/test.ts');
      const code = 'const a: number = 1;';
      const explicitTsconfig = path.join(fixtures, 'tsconfig.json');
      const options = { tsconfig: explicitTsconfig };
      const cache = new TsconfigCache(explicitTsconfig);

      transformSync(filename, code, options, cache);

      const result = transformSync(filename, code, options, cache);
      expect(result.tsconfigFilePaths).toStrictEqual([explicitTsconfig]);
    });
  });

  describe('result properties', () => {
    it('should return helpersUsed', async () => {
      const result = await transform('test.ts', 'const x: number = 1;');
      expect(result.helpersUsed).toBeDefined();
      expect(typeof result.helpersUsed).toBe('object');
    });

    it('should return errors array', async () => {
      const result = await transform('test.ts', 'const x: number = 1;');
      expect(Array.isArray(result.errors)).toBe(true);
    });

    it('should return warnings array', async () => {
      const result = await transform('test.ts', 'const x: number = 1;');
      expect(Array.isArray(result.warnings)).toBe(true);
    });

    it('should return tsconfigFilePaths array', async () => {
      const result = await transform('test.ts', 'const x: number = 1;');
      expect(Array.isArray(result.tsconfigFilePaths)).toBe(true);
    });

    it('should return sourcemap with proper structure', async () => {
      const result = await transform('test.ts', 'const x: number = 1;', {
        sourcemap: true,
      });
      expect(result.map).toBeDefined();
      expect(result.map?.sources).toBeDefined();
      expect(result.map?.mappings).toBeDefined();
      expect(result.map?.sources).toContain('test.ts');
    });
  });

  describe('error handling', () => {
    it('should handle syntax errors gracefully', async () => {
      const result = await transform('test.ts', 'const x: = 1;');
      // Oxc parser recovers from errors, so code may still be produced
      expect(result.errors.length).toBeGreaterThan(0);
      for (const error of result.errors) {
        expect(error).toBeInstanceOf(Error);
        expect(typeof error.message).toBe('string');
      }
    });

    it('should handle syntax errors gracefully (sync)', () => {
      const result = transformSync('test.ts', 'const x: = 1;');
      // Oxc parser recovers from errors, so code may still be produced
      expect(result.errors.length).toBeGreaterThan(0);
      for (const error of result.errors) {
        expect(error).toBeInstanceOf(Error);
        expect(typeof error.message).toBe('string');
      }
    });
  });

  describe('helpers option', () => {
    // Code that triggers helper usage: class with decorators
    const decoratorCode = `
      function decorator(target: any) { return target; }
      @decorator
      class MyClass {
        field = 1;
      }
    `;

    it('should use Runtime mode by default', async () => {
      const result = await transform('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
      // Runtime mode imports from runtime package
      expect(result.code).toContain('@oxc-project/runtime');
      expect(result.code).not.toContain('babelHelpers');
    });

    it('should use Runtime mode when set', async () => {
      const result = await transform('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
        helpers: {
          mode: 'Runtime',
        },
      });
      expect(result.errors).toHaveLength(0);
      // Runtime mode imports from runtime package
      expect(result.code).toContain('@oxc-project/runtime');
      expect(result.code).not.toContain('babelHelpers');
    });

    it('should use External mode when explicitly set', async () => {
      const result = await transform('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
        helpers: {
          mode: 'External',
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('babelHelpers');
      expect(result.code).not.toContain('@oxc-project/runtime');
    });

    it('should track helpers used in helpersUsed', async () => {
      const result = await transform('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(Object.keys(result.helpersUsed).length).toBeGreaterThan(0);
    });

    it('should use Runtime mode by default (sync)', () => {
      const result = transformSync('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('@oxc-project/runtime');
    });

    it('should use External mode when set (sync)', () => {
      const result = transformSync('test.ts', decoratorCode, {
        tsconfig: {
          compilerOptions: {
            experimentalDecorators: true,
          },
        },
        helpers: {
          mode: 'External',
        },
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('babelHelpers');
    });
  });

  describe('lang option', () => {
    it('should treat .js file as TypeScript with lang: ts', async () => {
      const result = await transform('file.js', 'const x: number = 1;', {
        lang: 'ts',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('const x = 1;\n');
    });

    it('should treat .js file as TypeScript with lang: ts (sync)', () => {
      const result = transformSync('file.js', 'const x: number = 1;', {
        lang: 'ts',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('const x = 1;\n');
    });

    it('should error when .js file has TS syntax without lang override', async () => {
      const result = await transform('file.js', 'const x: number = 1;');
      // Without lang override, .js file should not accept TypeScript type annotations
      expect(result.errors.length).toBeGreaterThan(0);
    });
  });

  describe('sourceType option', () => {
    it('should treat code as module', async () => {
      const result = await transform('test.ts', 'export const x: number = 1;', {
        sourceType: 'module',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('export');
    });

    it('should treat code as script', async () => {
      const result = await transform('test.ts', 'const x: number = 1;', {
        sourceType: 'script',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('const x = 1;\n');
    });

    it('should treat code as commonjs', async () => {
      const result = await transform('test.js', 'const x = 1;', {
        sourceType: 'commonjs',
      });
      expect(result.errors).toHaveLength(0);
    });

    it('should treat code as unambiguous', async () => {
      const result = await transform('test.ts', 'export const x: number = 1;', {
        sourceType: 'unambiguous',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('export');
    });

    it('should work with sourceType module (sync)', () => {
      const result = transformSync('test.ts', 'export const x: number = 1;', {
        sourceType: 'module',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('export');
    });

    it('should combine lang and sourceType', async () => {
      const result = await transform('file.js', 'export const x: number = 1;', {
        lang: 'ts',
        sourceType: 'module',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('export const x = 1;\n');
    });

    it('should combine lang and sourceType (sync)', () => {
      const result = transformSync('file.js', 'export const x: number = 1;', {
        lang: 'ts',
        sourceType: 'module',
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toBe('export const x = 1;\n');
    });
  });

  describe('define', () => {
    it('should replace global identifiers', async () => {
      const result = await transform('test.ts', 'console.log(process.env.NODE_ENV);', {
        define: {
          'process.env.NODE_ENV': '"production"',
        },
        tsconfig: false,
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('"production"');
      expect(result.code).not.toContain('process.env.NODE_ENV');
    });

    it('should replace global identifiers (sync)', () => {
      const result = transformSync('test.ts', 'console.log(process.env.NODE_ENV);', {
        define: {
          'process.env.NODE_ENV': '"production"',
        },
        tsconfig: false,
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('"production"');
      expect(result.code).not.toContain('process.env.NODE_ENV');
    });
  });

  describe('inject', () => {
    it('should inject namespace import', async () => {
      const result = await transform('test.ts', 'console.log(Buffer.from("hello"));', {
        inject: {
          Buffer: 'buffer',
        },
        tsconfig: false,
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('import');
      expect(result.code).toContain('buffer');
    });

    it('should inject namespace import (sync)', () => {
      const result = transformSync('test.ts', 'console.log(Buffer.from("hello"));', {
        inject: {
          Buffer: 'buffer',
        },
        tsconfig: false,
      });
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('import');
      expect(result.code).toContain('buffer');
    });
  });

  describe('enum', () => {
    // Regression for https://github.com/rolldown/rolldown/issues/9312
    // String-enum alias members must produce forward-only `X["Default"] = "Light"`
    // assignment, not the buggy reverse-mapping form
    // `X[X["Default"] = X.Light] = "Default"` which overwrites the original
    // member's reverse mapping.
    it('emits forward-only assignment for string-enum alias members', () => {
      const code = `
export enum Theme {
  Light = "Light",
  Dark = "Dark",
  Default = Theme.Light,
}
`;
      const result = transformSync('test.ts', code);
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('Theme["Default"] = "Light";');
      expect(result.code).not.toContain('Theme[Theme["Default"]');
    });

    it('keeps reverse mapping for numeric-enum alias members', () => {
      const code = `
export enum Num {
  A = 1,
  B = 2,
  C = A,
}
`;
      const result = transformSync('test.ts', code);
      expect(result.errors).toHaveLength(0);
      expect(result.code).toContain('Num[Num["C"] = 1] = "C";');
    });
  });

  describe('inputMap', () => {
    // Use TypeScript code so the transformation actually produces meaningful sourcemaps.
    // This simulates: original.ts (TS) -> intermediate.js (via previous tool) -> final.js (via transform)
    const tsCode = 'const a: number = 1;\n';
    const intermediateCode = 'const a = 1;\n';
    const intermediateMap = {
      version: 3 as const,
      sources: ['original.ts'],
      sourcesContent: [tsCode],
      names: [],
      mappings: 'AAAA,MAAM,IAAY',
    };

    it('should collapse inputMap with output sourcemap', async () => {
      const result = await transform('intermediate.js', intermediateCode, {
        sourcemap: true,
        inputMap: intermediateMap,
      });

      expect(result.code).toBe('const a = 1;\n');
      expect(result.map).toBeDefined();
      // The collapsed map should trace back to the original TypeScript source
      expect(result.map?.sources).toEqual(['original.ts']);
      expect(result.map?.sourcesContent).toEqual([tsCode]);
    });

    it('should collapse inputMap with output sourcemap (sync)', () => {
      const result = transformSync('intermediate.js', intermediateCode, {
        sourcemap: true,
        inputMap: intermediateMap,
      });

      expect(result.code).toBe('const a = 1;\n');
      expect(result.map).toBeDefined();
      // The collapsed map should trace back to the original TypeScript source
      expect(result.map?.sources).toEqual(['original.ts']);
      expect(result.map?.sourcesContent).toEqual([tsCode]);
    });

    it('should not produce map when sourcemap is disabled', async () => {
      const result = await transform('intermediate.js', intermediateCode, {
        sourcemap: false,
        inputMap: intermediateMap,
      });

      expect(result.code).toBe('const a = 1;\n');
      expect(result.map).toBeUndefined();
    });

    it('should work without inputMap when sourcemap is enabled', async () => {
      const result = await transform('test.js', 'const a = 1;', {
        sourcemap: true,
      });

      expect(result.code).toBe('const a = 1;\n');
      expect(result.map).toBeDefined();
      expect(result.map?.sources).toEqual(['test.js']);
    });
  });
});
