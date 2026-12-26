import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { rolldown, watch, type RolldownLog } from 'rolldown';
import { dev, scan } from 'rolldown/experimental';
import { describe, expect, test, vi } from 'vitest';

function withTempDir<T>(fn: (dir: string) => Promise<T>): Promise<T> {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-checks-severity-'));
  return fn(dir).finally(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });
}

describe('checks severity', () => {
  test('unresolvedImport: true, "warn", false preserve existing warning behavior', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      fs.writeFileSync(entry, `import 'missing-pkg';\n`);

      for (const setting of [true, 'warn'] as const) {
        const logs: RolldownLog[] = [];
        const bundle = await rolldown({
          input: entry,
          cwd: dir,
          checks: { unresolvedImport: setting },
          onLog(_level, log) {
            logs.push(log);
          },
        });
        try {
          const { output } = await bundle.generate({});
          expect(output[0].code).toContain(`"missing-pkg"`);
        } finally {
          await bundle.close();
        }
        expect(logs.map((l) => l.code)).toContain('UNRESOLVED_IMPORT');
      }

      const suppressedLogs: RolldownLog[] = [];
      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        checks: { unresolvedImport: false },
        onLog(_level, log) {
          suppressedLogs.push(log);
        },
      });
      try {
        await bundle.generate({});
      } finally {
        await bundle.close();
      }
      expect(suppressedLogs.map((l) => l.code)).not.toContain('UNRESOLVED_IMPORT');
    }));

  test('unresolvedImport: "error" fails write (without writing files) and scan', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      const outDir = path.join(dir, 'dist');
      fs.writeFileSync(entry, `import 'missing-pkg';\n`);

      const hooks: string[] = [];
      const plugin = {
        name: 'lifecycle-spy',
        buildEnd(err?: Error) {
          hooks.push(err ? 'buildEnd:err' : 'buildEnd:ok');
        },
        writeBundle() {
          hooks.push('writeBundle');
        },
        closeBundle(err?: Error) {
          hooks.push(err ? 'closeBundle:err' : 'closeBundle:ok');
        },
      };

      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        checks: { unresolvedImport: 'error' },
        plugins: [plugin],
      });
      try {
        await expect(bundle.write({ dir: outDir })).rejects.toThrow(/UNRESOLVED_IMPORT/);
      } finally {
        await bundle.close();
      }
      expect(fs.existsSync(outDir)).toBe(false);
      expect(hooks).toEqual(['buildEnd:err', 'closeBundle:err']);

      await expect(
        scan({
          input: entry,
          cwd: dir,
          checks: { unresolvedImport: 'error' },
        }),
      ).rejects.toThrow(/UNRESOLVED_IMPORT/);
    }));

  test('scan-stage check ("eval": "error") fails scan() and write() without writing files', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      const outDir = path.join(dir, 'dist');
      fs.writeFileSync(entry, `console.log(eval('1'));\n`);

      const writeBundle = vi.fn();
      const buildEnd = vi.fn();
      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        checks: { eval: 'error' },
        plugins: [{ name: 'spy', buildEnd, writeBundle }],
      });
      try {
        await expect(bundle.write({ dir: outDir })).rejects.toThrow(/EVAL/);
      } finally {
        await bundle.close();
      }
      expect(fs.existsSync(outDir)).toBe(false);
      expect(writeBundle).not.toHaveBeenCalled();
      expect(buildEnd).toHaveBeenCalledWith(expect.any(Error));

      await expect(
        scan({
          input: entry,
          cwd: dir,
          checks: { eval: 'error' },
        }),
      ).rejects.toThrow(/EVAL/);
    }));

  test('link-stage check ("circularDependency": "error") fails before writing to disk and emits remaining warnings', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      const outDir = path.join(dir, 'dist');
      fs.writeFileSync(entry, `import './a.js';\nconsole.log(eval('1'));\n`);
      fs.writeFileSync(path.join(dir, 'a.js'), `import './b.js';\nexport const a = 1;\n`);
      fs.writeFileSync(path.join(dir, 'b.js'), `import './a.js';\nexport const b = 2;\n`);

      const logs: RolldownLog[] = [];
      const renderError = vi.fn();
      const generateBundle = vi.fn();
      const writeBundle = vi.fn();
      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        checks: { circularDependency: 'error', eval: 'warn' },
        onLog(_level, log) {
          logs.push(log);
        },
        plugins: [{ name: 'spy', renderError, generateBundle, writeBundle }],
      });
      try {
        await expect(bundle.write({ dir: outDir })).rejects.toThrow(/CIRCULAR_DEPENDENCY/);
      } finally {
        await bundle.close();
      }
      expect(fs.existsSync(outDir)).toBe(false);
      expect(writeBundle).not.toHaveBeenCalled();
      expect(generateBundle).not.toHaveBeenCalled();
      expect(renderError).toHaveBeenCalledWith(expect.any(Error));
      // Remaining non-promoted warnings must still be emitted before failing.
      expect(logs.map((l) => l.code)).toContain('EVAL');
      expect(logs.map((l) => l.code)).not.toContain('CIRCULAR_DEPENDENCY');
    }));

  test('a plugin can filter ordinary warnings but cannot swallow a check error', () =>
    withTempDir(async (cwd) => {
      fs.writeFileSync(path.join(cwd, 'main.js'), "import 'missing-pkg'; console.log(eval('1'));");
      const codes: (string | undefined)[] = [];
      const onLog = vi.fn();
      await using bundle = await rolldown({
        cwd,
        input: './main.js',
        checks: { unresolvedImport: 'error', eval: 'warn' },
        onLog,
        plugins: [
          {
            name: 'filter',
            onLog(_level, log) {
              codes.push(log.code);
              return false;
            },
          },
        ],
      });
      await expect(bundle.generate({})).rejects.toThrow(/UNRESOLVED_IMPORT/);
      expect(codes).toEqual(['EVAL']);
      expect(onLog).not.toHaveBeenCalled();
    }));

  test('checks files emitted during generateBundle before writing', () =>
    withTempDir(async (cwd) => {
      fs.writeFileSync(path.join(cwd, 'main.js'), 'export default 1;');
      await using bundle = await rolldown({
        cwd,
        input: './main.js',
        checks: { filenameConflict: 'error' },
        plugins: [
          {
            name: 'conflict',
            generateBundle() {
              for (const source of ['a', 'b']) {
                this.emitFile({ type: 'asset', fileName: 'file.txt', source });
              }
            },
          },
        ],
      });
      await expect(bundle.write({ dir: 'dist' })).rejects.toThrow(/FILE_NAME_CONFLICT/);
      expect(fs.existsSync(path.join(cwd, 'dist'))).toBe(false);
    }));

  test('error check still fails when logLevel is silent', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      fs.writeFileSync(entry, `console.log(eval('1'));\n`);

      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        logLevel: 'silent',
        checks: { eval: 'error' },
      });
      try {
        await expect(bundle.generate({})).rejects.toThrow(/EVAL/);
      } finally {
        await bundle.close();
      }
    }));

  test('invalid check severity string rejects cleanly instead of panicking', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      fs.writeFileSync(entry, `export const x = 1;\n`);

      const logs: RolldownLog[] = [];
      const bundle = await rolldown({
        input: entry,
        cwd: dir,
        // @ts-expect-error -- intentionally invalid value
        checks: { eval: 'bogus' },
        onLog(_level, log) {
          logs.push(log);
        },
      });
      try {
        await expect(bundle.generate({})).rejects.toThrow(/Invalid value for `checks\.eval`/);
      } finally {
        await bundle.close();
      }
      expect(logs.map((l) => l.code)).toContain('INVALID_OPTION');
    }));

  test('watch() emits ERROR event when checks.unresolvedImport is "error"', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      fs.writeFileSync(entry, `import 'missing-pkg';\n`);

      const watcher = watch({
        input: entry,
        cwd: dir,
        checks: { unresolvedImport: 'error' },
        output: { dir: path.join(dir, 'dist') },
        watch: { skipWrite: true },
      });

      const errorMessage = await new Promise<string>((resolve, reject) => {
        const timeout = setTimeout(() => reject(new Error('watcher timed out')), 10_000);
        watcher.on('event', (event) => {
          if (event.code === 'ERROR') {
            clearTimeout(timeout);
            resolve(event.error.message);
          } else if (event.code === 'BUNDLE_END') {
            clearTimeout(timeout);
            reject(new Error('expected watcher build to fail'));
          }
        });
      });

      await watcher.close();
      expect(errorMessage).toContain('UNRESOLVED_IMPORT');
    }));

  test('dev() reports build error when checks.unresolvedImport is "error"', () =>
    withTempDir(async (dir) => {
      const entry = path.join(dir, 'main.js');
      fs.writeFileSync(entry, `import 'missing-pkg';\n`);

      let outputError: unknown;
      const engine = await dev(
        {
          input: entry,
          cwd: dir,
          checks: { unresolvedImport: 'error' },
          experimental: { devMode: { implement: '', lazy: false } },
        },
        { format: 'esm', codeSplitting: false },
        {
          watch: { skipWrite: true },
          onOutput(result) {
            if (result instanceof Error) {
              outputError = result;
            }
          },
        },
      );
      try {
        await engine.run();
      } finally {
        await engine.close();
      }
      expect(outputError).toBeInstanceOf(Error);
      expect(String(outputError)).toContain('UNRESOLVED_IMPORT');
    }));
});
