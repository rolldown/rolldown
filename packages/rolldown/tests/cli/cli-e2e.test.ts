import { stripVTControlCharacters as stripAnsi } from 'node:util';
import { $, execa } from 'execa';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { isWasiTest, projectDir, testsDir } from 'rolldown-tests/utils';
import { describe, expect, it, test, vi } from 'vitest';

function cliFixturesDir(...joined: string[]) {
  return testsDir('cli/fixtures', ...joined);
}

// remove `Finished in x ms` since it is not deterministic
// remove Ansi colors for snapshot testing
// replace version number for snapshot testing
function cleanStdout(stdout: string) {
  return stripAnsi(stdout)
    .replace(/rolldown v(?<version>\S+) Finished in \d+(\.\d+)? (s|ms|us|ns)/g, '')
    .replace(/* Match `rolldown v*)` */ /rolldown\sv.*\)/, 'rolldown VERSION)');
}

// Run the CLI entry with node directly: on Windows the `rolldown` bin is a `.cmd` shim, and
// cancelling it kills only `cmd.exe`, leaving rolldown running.
function startRolldown(
  args: string[],
  options: { cwd: string; cancelSignal: AbortSignal; env?: NodeJS.ProcessEnv },
) {
  return execa(process.execPath, [projectDir('bin/cli.mjs'), ...args], {
    ...options,
    reject: false,
  });
}

// Windows has no SIGTERM: cancelling terminates the process instead of letting it exit with 0.
const CANCELLED_EXIT = process.platform === 'win32' ? [null, 'SIGTERM'] : [0, null];

function createStreamWaiter(stream: NodeJS.ReadableStream) {
  let output = '';
  stream.on('data', (data) => {
    output += data.toString();
  });
  return {
    waitFor(predicate: string, options?: { timeout?: number }) {
      return vi.waitUntil(() => output.includes(predicate), options);
    },
  };
}

describe('should not hang after running', () => {
  test.skip('basic', async () => {
    const cwd = cliFixturesDir('no-config');
    const _ret = execa(`rolldown`, { cwd });
  });
});

describe('basic arguments', () => {
  test('should render help message for empty args', async () => {
    const ret = await execa`rolldown`;

    expect(ret.exitCode).toBe(0);
    expect(cleanStdout(ret.stdout)).toMatchSnapshot();
  });

  test('should not show warning with supported Node.js version', async () => {
    // NOTE: we only run tests with supported Node.js versions
    const ret = await execa`rolldown`;

    expect(ret.exitCode).toBe(0);
    expect(ret.stdout).toContain('rolldown v');
    expect(ret.stdout).not.toContain('Please upgrade your Node.js version');
  });

  test('should print version with --version', async () => {
    const ret = await execa`rolldown --version`;

    expect(ret.exitCode).toBe(0);
    expect(ret.stdout).toMatch(/rolldown v\d+/);
  });

  test('should print version with -v', async () => {
    const ret = await execa`rolldown -v`;

    expect(ret.exitCode).toBe(0);
    expect(ret.stdout).toMatch(/rolldown v\d+/);
  });

  test('should print help with --help', async () => {
    const ret = await execa`rolldown --help`;

    expect(ret.exitCode).toBe(0);
    expect(cleanStdout(ret.stdout)).toMatchSnapshot();
  });

  test('should print help with -h', async () => {
    const ret = await execa`rolldown -h`;

    expect(ret.exitCode).toBe(0);
    expect(cleanStdout(ret.stdout)).toMatchSnapshot();
  });

  test('should show help when --help is used with other arguments (#8523)', async () => {
    const cwd = cliFixturesDir('cli-option-string');
    const ret = await execa({ cwd })`rolldown index.ts -o dist/lib.js --help`;

    expect(ret.exitCode).toBe(0);
    expect(cleanStdout(ret.stdout)).toMatchSnapshot();
  });
});

describe('cli options for bundling', () => {
  it.each(['bundler-timings', 'plugin-timings'])('accepts --checks.%s', async (option) => {
    const cwd = cliFixturesDir('no-config');
    const status = await execa('rolldown', ['index.js', `--checks.${option}`], { cwd });
    expect(status.exitCode).toBe(0);
    expect(status.stderr).not.toContain('Invalid');
    expect(status.stderr).not.toContain('Unknown');
  });

  it('supports --checks.eval error/warn/false/true on CLI', async () => {
    const cwd = cliFixturesDir('cli-silent');
    const errRun = await execa('rolldown', ['index.js', '--checks.eval', 'error'], {
      cwd,
      reject: false,
    });
    expect(errRun.exitCode).toBe(1);
    expect(errRun.stdout + errRun.stderr).toContain('[EVAL]');

    const warnRun = await execa('rolldown', ['index.js', '--checks.eval', 'warn'], { cwd });
    expect(warnRun.exitCode).toBe(0);
    expect(warnRun.stderr).toContain('[EVAL]');

    const trueRun = await execa('rolldown', ['index.js', '--checks.eval', 'true'], { cwd });
    expect(trueRun.exitCode).toBe(0);
    expect(trueRun.stderr).toContain('[EVAL]');

    const falseRun = await execa('rolldown', ['index.js', '--checks.eval', 'false'], { cwd });
    expect(falseRun.exitCode).toBe(0);
    expect(falseRun.stderr).not.toContain('[EVAL]');

    const invalidRun = await execa('rolldown', ['index.js', '--checks.eval', 'invalid'], {
      cwd,
      reject: false,
    });
    expect(invalidRun.exitCode).toBe(1);
    expect(invalidRun.stdout + invalidRun.stderr).toContain('Invalid value for option checks eval');
  });

  it.each([{ args: ['1.ts', '--input', './2.js'] }, { args: ['--input', '1.ts', '--', '2.js'] }])(
    'should error when `--input` and positional args are both used: $args',
    async ({ args }) => {
      const cwd = cliFixturesDir('cli-multi-entries');
      const status = await execa('rolldown', args, { cwd, reject: false });
      expect(status.exitCode).toBe(1);
      expect(status.stdout).toContain('Either use --input, or pass input path as argument');
    },
  );

  it.each([
    { flag: '--help', output: 'USAGE rolldown' },
    { flag: '-h', output: 'USAGE rolldown' },
    { flag: '--version', output: 'rolldown v' },
    { flag: '-v', output: 'rolldown v' },
  ])(
    'should let $flag win over the `--input` and positional args conflict',
    async ({ flag, output }) => {
      const cwd = cliFixturesDir('cli-multi-entries');
      const status = await execa('rolldown', ['1.ts', '--input', './2.js', flag], { cwd });
      expect(status.exitCode).toBe(0);
      expect(cleanStdout(status.stdout)).toContain(output);
      expect(cleanStdout(status.stdout)).not.toContain('Either use --input');
    },
  );

  it.each([
    { args: ['--', '1.ts'], entries: ['1'] },
    { args: ['--', '1.ts', '2.js'], entries: ['1', '2'] },
    { args: ['1.ts', '--', '2.js'], entries: ['1', '2'] },
  ])('bundles positional entries after --: $args', async ({ args, entries }) => {
    const cwd = cliFixturesDir('cli-multi-entries');
    const status = await execa('rolldown', args, { cwd });
    expect(status.exitCode).toBe(0);
    for (const entry of entries) {
      expect(status.stdout).toContain(`console.log("${entry}")`);
    }
  });

  it('bundles a filename beginning with - after --', async () => {
    const cwd = cliFixturesDir('cli-positional-delimiter');
    const status = await execa('rolldown', ['--', '-entry.js'], { cwd });
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toContain('console.log("dash-entry")');
    expect(status.stdout).not.toContain('unrecognized');
  });

  it('should handle single boolean option', async () => {
    const cwd = cliFixturesDir('cli-option-boolean');
    const status = await $({ cwd })`rolldown index.ts --minify -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle single boolean short options', async () => {
    const cwd = cliFixturesDir('cli-option-short-boolean');
    const status = await $({ cwd })`rolldown index.ts -m -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle single string options', async () => {
    const cwd = cliFixturesDir('cli-option-string');
    const status = await $({
      cwd,
    })`rolldown index.ts --format cjs -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle single array options', async () => {
    const cwd = cliFixturesDir('cli-option-array');
    const status = await $({
      cwd,
    })`rolldown index.ts --external node:path --external node:url -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle single object options', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    const status = await $({
      cwd,
    })`rolldown index.ts --module-types .123:text --module-types notjson:json --module-types .b64:base64 -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle comma-separated object options', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    const status = await $({
      cwd,
    })`rolldown index.ts --module-types .123:text,notjson:json,.b64:base64 -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('camelCases kebab-case keys in nested dot options', async () => {
    // cac only camelCases top-level option names; nested dot-notation keys
    // (e.g. `--generated-code.profiler-names`) must be camelCased too (#9932).
    // Every option below is a real rolldown option spanning several families
    // (output: generated-code / advanced-chunks; input: transform / optimization
    // / checks). The config function asserts the camelCased shape it receives,
    // so an unconverted (or non-existent) key throws and fails the run.
    const cwd = cliFixturesDir('cli-option-nested-kebab');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.js --generated-code.symbols --generated-code.profiler-names --advanced-chunks.min-share-count 2 --transform.assumptions.object-rest-no-symbols --transform.typescript.only-remove-type-imports --optimization.inline-const --checks.circular-dependency`;

    expect(status.exitCode).toBe(0);
  });

  it('should handle comma-separated object options mixed with single object', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    const status = await $({
      cwd,
    })`rolldown index.ts --module-types .123:text,notjson:json --module-types .b64:base64 -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle deprecated key=value syntax with warning', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    const status = await $({
      cwd,
    })`rolldown index.ts --module-types .123=text,notjson=json,.b64=base64 -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
    expect(status.stdout).toContain(
      'Using `key=value` syntax for `--module-types` is deprecated. Use `key:value` instead.',
    );
  });

  it('should handle negative boolean options', async () => {
    const cwd = cliFixturesDir('cli-option-no-external-live-bindings');
    const status = await $({
      cwd,
    })`rolldown index.ts --format iife --external node:fs --no-external-live-bindings`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle pass `-s` options in any position', async () => {
    const cwd = cliFixturesDir('cli-option-sourcemap');
    const status = await $({ cwd })`rolldown index.ts -s -d dist`;
    expect(status.exitCode).toBe(0);
    expect(fs.existsSync(path.join(cwd, 'dist/index.js.map'))).toBe(true);
  });

  it('should handle nested options', async () => {
    const cwd = cliFixturesDir('cli-option-nested');
    const status = await $({
      cwd,
    })`rolldown index.js --transform.define __DEFINE__:defined`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should handle multiple define arguments with comma-separated syntax', async () => {
    const cwd = cliFixturesDir('cli-option-multiple-define');
    const status = await $({
      cwd,
    })`rolldown index.js --transform.define __A__:A,__B__:B,__C__:C -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
    const file = path.resolve(cwd, 'dist/index.js');
    const content = fs.readFileSync(file, 'utf-8');
    expect(content).toContain('console.log("A:", A)');
    expect(content).toContain('console.log("B:", B)');
    expect(content).toContain('console.log("C:", C)');
  });

  it('cli default options', async () => {
    const cwd = cliFixturesDir('cli-default-option');
    const status = await $({ cwd })`rolldown -c`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('prints final UTF-8 and binary byte lengths', async () => {
    const cwd = cliFixturesDir('cli-output-sizes');
    const { stdout } = await $({ cwd })`rolldown -c`;
    const text = stripAnsi(stdout);
    expect(text).toMatch(/entry\.js\s+chunk.*3\.00 kB/);
    expect(text).toMatch(/text\.txt\s+asset.*2\.00 kB/);
    expect(text).toMatch(/bytes\.bin\s+asset.*1\.23 kB/);
  });

  it('validate cli options', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    try {
      await $({ cwd })`rolldown index.ts --format INCORRECT`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.message).matchSnapshot();
    }
  });

  it('should error when -d option is used without a value', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    try {
      await $({ cwd })`rolldown 1.ts -d`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('Option `--dir` requires a value');
    }
  });

  it('should error when --dir option is used without a value', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    try {
      await $({ cwd })`rolldown 1.ts --dir`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('Option `--dir` requires a value');
    }
  });

  it('should work when -d option is used with a value', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    const status = await $({ cwd })`rolldown 1.ts -d dist`;
    expect(status.exitCode).toBe(0);
  });

  it('should work when -d option is used with current directory', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    const status = await $({ cwd })`rolldown 1.ts -d .`;
    expect(status.exitCode).toBe(0);
  });

  it('should error when -o option is used without a value', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    try {
      await $({ cwd })`rolldown 1.ts -o`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('Option `--file` requires a value');
    }
  });

  it('should error when --file option is used without a value', async () => {
    const cwd = cliFixturesDir('cli-multi-entries');
    try {
      await $({ cwd })`rolldown 1.ts --file`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('Option `--file` requires a value');
    }
  });

  it('should warn on unrecognized options but still bundle', async () => {
    const cwd = cliFixturesDir('cli-option-string');
    const status = await $({ cwd })`rolldown index.ts --someRandomFlag -d dist`;
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toContain('unrecognized');
  });

  it('should handle camelCase options (e.g. --moduleTypes) (#8410)', async () => {
    const cwd = cliFixturesDir('cli-option-object');
    const status = await $({
      cwd,
    })`rolldown index.ts --moduleTypes .123:text,notjson:json,.b64:base64 -d dist`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });
});

describe('config', () => {
  it('should bundle in ext-js-syntax-cjs', async () => {
    const cwd = cliFixturesDir('ext-js-syntax-cjs');
    const status = await $({ cwd })`rolldown -c rolldown.config.js`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });
  it('should bundle in cjs-config-with-replace-plugin', async () => {
    const cwd = cliFixturesDir('cjs-config-with-replace-plugin');
    const status = await $({ cwd })`rolldown -c rolldown.config.cjs`;
    expect(status.exitCode).toBe(0);
    const file = path.resolve(cwd, 'dist/index.js');
    const content = fs.readFileSync(file, 'utf-8');
    expect(content).toContain('console.log(1)');
  });
  it('should not bundle in ext-js-syntax-esm', async () => {
    const cwd = cliFixturesDir('ext-js-syntax-esm');
    try {
      const _ = await $({ cwd })`rolldown -c rolldown.config.js`;
    } catch (err) {
      expect(err).not.toBeUndefined();
    }
  });
  it('should allow loading ts config', async () => {
    const cwd = cliFixturesDir('ext-ts');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });
  it('should allow loading cts config', async () => {
    const cwd = cliFixturesDir('ext-cts');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.cts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });
  it('should allow loading mts config', async () => {
    const cwd = cliFixturesDir('ext-mts');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.mts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });
  it('should allow loading ts config with tsx', async () => {
    const cwd = cliFixturesDir('ext-ts');
    const status = await $({
      cwd,
      env: { NODE_OPTIONS: '--import=tsx' },
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should allow loading ts config with oxnode', async () => {
    const cwd = cliFixturesDir('ext-ts');
    const status = await $({
      cwd,
      env: { NODE_OPTIONS: '--import=@oxc-node/core/register' },
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should allow loading ts config from non-working dir', async () => {
    const cwd = cliFixturesDir();
    const status = await $({ cwd })`rolldown -c ./ext-ts/rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should allow multiply options', async () => {
    const cwd = cliFixturesDir('config-multiply-options');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should allow multiply output', async () => {
    const cwd = cliFixturesDir('config-multiply-output');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should support custom cli arguments', async () => {
    const cwd = cliFixturesDir('cli-with-custom-args');

    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.js --customArg=customValue`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should support environment option', async () => {
    const cwd = cliFixturesDir('cli-environment-option');

    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.js --environment PRODUCTION,FOO:bar,HOST:http://localhost:4000`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it.skipIf(process.platform !== 'linux' || isWasiTest)(
    'should apply environment option before loading the binding',
    async () => {
      const cwd = cliFixturesDir('cli-environment-option');

      const status = await $({
        cwd,
        env: {
          ROLLDOWN_WORKER_THREADS: undefined,
          TOKIO_WORKER_THREADS: undefined,
        },
      })`rolldown -c rolldown.config.js --environment PRODUCTION,FOO:bar,HOST:http://localhost:4000,ROLLDOWN_WORKER_THREADS:2,ASSERT_ROLLDOWN_WORKER_THREADS:true`;
      expect(status.exitCode).toBe(0);
    },
  );

  it('should allow multiply output + call options hook once  + call outputOptions hook', async () => {
    const cwd = cliFixturesDir('config-multiply-output-with-options-hooks');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.ts`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should resolve rolldown.config.cjs', async () => {
    const cwd = cliFixturesDir('cli-with-config');
    const status = await $({ cwd })`rolldown -c`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should failed to resolve rolldown.config files', async () => {
    const cwd = cliFixturesDir('cli-without-config');
    try {
      const _ = await $({ cwd })`rolldown -c`;
    } catch (err) {
      expect(err).not.toBeUndefined();
    }
  });

  it('should error when config exports null', async () => {
    const cwd = cliFixturesDir('config-invalid-export');
    try {
      await $({ cwd })`rolldown -c rolldown.config.js`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('expected object or array, got null');
    }
  });

  it('should error when config function returns non-object', async () => {
    const cwd = cliFixturesDir('config-invalid-export');
    try {
      await $({ cwd })`rolldown -c rolldown.config.ts`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('expected object or array, got 123');
    }
  });

  it('should allow CLI options to override config values', async () => {
    const cwd = cliFixturesDir('cli-override-config');
    const status = await $({ cwd })`rolldown -c rolldown.config.js --format cjs`;
    expect(status.exitCode).toBe(0);
    const file = path.resolve(cwd, 'dist/index.js');
    const content = fs.readFileSync(file, 'utf-8');
    // Config has format: 'esm', CLI overrides with --format cjs
    expect(content).toContain('exports.foo');
    expect(content).not.toContain('export {');
  });

  it('should load config with --configLoader native (mjs)', async () => {
    const cwd = cliFixturesDir('ext-mjs');
    const status = await $({
      cwd,
    })`rolldown -c rolldown.config.mjs --configLoader native`;
    expect(status.exitCode).toBe(0);
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it.runIf(process.features.typescript)(
    'should load ts config with --configLoader native',
    async () => {
      const cwd = cliFixturesDir('ext-ts');
      const status = await $({
        cwd,
      })`rolldown -c rolldown.config.ts --configLoader native`;
      expect(status.exitCode).toBe(0);
      expect(cleanStdout(status.stdout)).toMatchSnapshot();
    },
  );

  it('should handle `-c -w` without `-w` being consumed as config filename (#3248)', async () => {
    const cwd = cliFixturesDir('cli-config-with-watch');
    const controller = new AbortController();
    startRolldown(['-c', '-w'], { cwd, cancelSignal: controller.signal });
    await vi.waitFor(
      () => {
        expect(fs.existsSync(path.join(cwd, 'dist/index.js'))).toBe(true);
      },
      { timeout: 5_000 },
    );
    controller.abort();
  });
});

describe('diagnostics', () => {
  it('should not color diagnostics when NO_COLOR is set', async () => {
    const cwd = cliFixturesDir('diagnostic-color');
    try {
      await $({ cwd, env: { NO_COLOR: '1', FORCE_COLOR: undefined } })`rolldown index.js -d dist`;
      expect.unreachable();
    } catch (error: any) {
      expect(error.stdout).toContain('[UNRESOLVED_IMPORT]');
      expect(error.stdout).not.toContain('\x1b[');
    }
  });

  it('should not color the badges when NO_COLOR is set', async () => {
    const cwd = cliFixturesDir('diagnostic-color');
    // Only the real logger prints badges, and `ROLLDOWN_TEST` replaces it.
    const env = { NO_COLOR: '1', FORCE_COLOR: undefined, ROLLDOWN_TEST: undefined };
    const status = await $({ cwd, env, reject: false })`rolldown index.js --someRandomFlag -d dist`;
    expect(status.stderr).toContain(' WARN ');
    expect(status.stderr).toContain(' ERROR ');
    expect(status.stderr).not.toContain('\x1b[');
  });

  // https://github.com/rolldown/rolldown/issues/12472
  it('should print the warnings of a failed build before the error', async () => {
    const cwd = cliFixturesDir('failed-build-warning');
    // The real logger prints both to stderr, and `ROLLDOWN_TEST` replaces it.
    const env = { ROLLDOWN_TEST: undefined };
    const status = await execa('rolldown', ['entry.js'], { cwd, env, reject: false });
    expect(status.exitCode).toBe(1);
    expect(status.stderr.match(/\[(MODULE_LEVEL_DIRECTIVE|MISSING_EXPORT)\]/g)).toStrictEqual([
      '[MODULE_LEVEL_DIRECTIVE]',
      '[MISSING_EXPORT]',
    ]);
  });
});

describe('--silent', () => {
  const cwd = cliFixturesDir('cli-silent');
  // With the WASI binding, Node prints an `ExperimentalWarning` itself.
  const env = {
    NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --disable-warning=ExperimentalWarning`,
    // In debug builds, mimalloc prints its warnings to stderr.
    MIMALLOC_SHOW_ERRORS: '0',
  };

  function lines(output: string) {
    return stripAnsi(output).split(/\r?\n/).filter(Boolean);
  }

  it('prints neither warnings nor the build summary', async () => {
    const loud = await execa('rolldown', ['index.js', '-d', 'dist'], { cwd });
    expect(loud.stderr).toContain('[EVAL]');
    expect(loud.stdout).toContain('Finished in');

    fs.rmSync(path.join(cwd, 'dist'), { recursive: true, force: true });
    const status = await execa('rolldown', ['index.js', '-d', 'dist', '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toBe('');
    expect(status.stderr).toBe('');
    expect(fs.existsSync(path.join(cwd, 'dist/index.js'))).toBe(true);
  });

  it('still prints the bundle written to stdout', async () => {
    const status = await execa('rolldown', ['index.js', '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toContain('eval(');
    expect(status.stderr).toBe('');
  });

  it('still passes every log to the onLog option', async () => {
    const loud = await execa('rolldown', ['-c', 'rolldown.config.mjs'], { cwd });
    expect(loud.stdout).toContain('(test plugin) info from plugin');
    expect(loud.stderr).toContain('(test plugin) warning from plugin');
    expect(loud.stderr).toContain('[EVAL]');

    const status = await execa('rolldown', ['-c', 'rolldown.config.mjs', '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(lines(status.stdout)).toStrictEqual([
      '[config] silent: true',
      '[onLog] info: PLUGIN_LOG',
      '[onLog] warn: PLUGIN_WARNING',
      '[onLog] warn: EVAL',
    ]);
    expect(status.stderr).toBe('');
  });

  it('still passes warnings to the onwarn option', async () => {
    const status = await execa('rolldown', ['-c', 'onwarn.config.mjs', '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(lines(status.stdout)).toStrictEqual(['[onwarn] EVAL']);
    expect(status.stderr).toBe('');
  });

  it('still fails when onLog turns a warning into an error', async () => {
    const status = await execa('rolldown', ['-c', 'log-to-error.config.mjs', '--silent'], {
      cwd,
      reject: false,
    });
    expect(status.exitCode).toBe(1);
    expect(status.stdout).toContain('Use of direct `eval`');
  });

  it('prints no warnings about the CLI arguments', async () => {
    const args = ['index.js', '-d', 'dist', '--someRandomFlag', '--module-types', '.txt=text'];
    const loud = await execa('rolldown', args, { cwd });
    expect(loud.stdout).toContain('unrecognized');
    expect(loud.stdout).toContain('`key=value` syntax');

    const status = await execa('rolldown', [...args, '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toBe('');
    expect(status.stderr).toBe('');
  });

  it('prints no logs of bundling a TypeScript config', async () => {
    const loud = await execa('rolldown', ['-c', 'warning.config.ts'], { cwd });
    expect(loud.stderr).toContain('warning.config.ts');

    const status = await execa('rolldown', ['-c', 'warning.config.ts', '--silent'], { cwd, env });
    expect(status.exitCode).toBe(0);
    expect(status.stdout).toBe('');
    expect(status.stderr).toBe('');
  });

  it('prints no watch progress', async () => {
    const watchCwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-silent-'));
    try {
      fs.cpSync(cwd, watchCwd, { recursive: true });
      const controller = new AbortController();
      const child = startRolldown(['-c', 'watch.config.mjs', '-w', '--silent'], {
        cwd: watchCwd,
        cancelSignal: controller.signal,
        env,
      });
      const stdoutWaiter = createStreamWaiter(child.stdout);
      try {
        await stdoutWaiter.waitFor('[writeBundle 1]', { timeout: 5_000 });
        // A second round makes sure the first one has printed everything it would print.
        fs.appendFileSync(path.join(watchCwd, 'index.js'), '// changed\n');
        await stdoutWaiter.waitFor('[writeBundle 2]', { timeout: 5_000 });
      } finally {
        controller.abort();
      }
      const { stdout, stderr } = await child;
      // A file system event for the copied files can start another round, so allow more rounds.
      const output = lines(stdout);
      expect(output.length).toBeGreaterThanOrEqual(2);
      for (const line of output) {
        expect(line).toMatch(/^\[writeBundle \d+\]$/);
      }
      // Killing the process can make a debug build of the WASI binding print a panic, so only
      // look for the warning about `eval` in `index.js`.
      expect(stderr).not.toContain('[EVAL]');
    } finally {
      fs.rmSync(watchCwd, { recursive: true, force: true });
    }
  });
});

describe('watch cli', () => {
  it('call closeBundle', async () => {
    const cwd = cliFixturesDir('close-bundle');
    const status = await $({ cwd })`rolldown -c`;
    expect(status.stdout).toContain('[test:closeBundle]');
    expect(status.exitCode).toBe(0);
  });

  it('should handle output options', async () => {
    const cwd = cliFixturesDir('watch-cli-option');
    const controller = new AbortController();
    const child = startRolldown(['index.ts', '-d', 'dist', '-w', '-s'], {
      cwd,
      cancelSignal: controller.signal,
    });
    const stdoutWaiter = createStreamWaiter(child.stdout);
    await stdoutWaiter.waitFor('waiting for changes...', { timeout: 5_000 });
    await vi.waitFor(() => {
      expect(fs.existsSync(path.join(cwd, 'dist'))).toBe(true);
      expect(fs.existsSync(path.join(cwd, 'dist/index.js.map'))).toBe(true);
    });
    controller.abort();
    await child;
    expect([child.exitCode, child.signalCode]).toStrictEqual(CANCELLED_EXIT);
  });

  it('should allow multiply options', async () => {
    const cwd = cliFixturesDir('config-multiply-options');
    const controller = new AbortController();
    const child = startRolldown(['-c', 'rolldown.config.ts', '-d', 'watch-dist-options', '-w'], {
      cwd,
      cancelSignal: controller.signal,
    });
    const stdoutWaiter = createStreamWaiter(child.stdout);
    await stdoutWaiter.waitFor('waiting for changes...', { timeout: 5_000 });
    await vi.waitFor(() => {
      expect(fs.existsSync(path.join(cwd, 'watch-dist-options/esm.js'))).toBe(true);
      expect(fs.existsSync(path.join(cwd, 'watch-dist-options/cjs.js'))).toBe(true);
    });
    controller.abort();
    await child;
    expect([child.exitCode, child.signalCode]).toStrictEqual(CANCELLED_EXIT);
  });

  it('should allow multiply output', async () => {
    const cwd = cliFixturesDir('config-multiply-output');
    const controller = new AbortController();
    const child = startRolldown(['-c', 'rolldown.config.ts', '-d', 'watch-dist-output', '-w'], {
      cwd,
      cancelSignal: controller.signal,
    });
    const stdoutWaiter = createStreamWaiter(child.stdout);
    await stdoutWaiter.waitFor('waiting for changes...', { timeout: 5_000 });
    await vi.waitFor(() => {
      expect(fs.existsSync(path.join(cwd, 'watch-dist-output/esm.js'))).toBe(true);
      expect(fs.existsSync(path.join(cwd, 'watch-dist-output/cjs.js'))).toBe(true);
    });
    controller.abort();
    await child;
    expect([child.exitCode, child.signalCode]).toStrictEqual(CANCELLED_EXIT);
  });

  it('should allow multiply output + call options hook once + call outputOptions hook', async () => {
    const cwd = cliFixturesDir('config-multiply-output-with-options-hooks');
    const status = await $({ cwd })`rolldown -c`;
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
    expect(status.exitCode).toBe(0);
  });

  it('should require both ROLLDOWN_WATCH and this.meta.watchMode to be false', async () => {
    const cwd = cliFixturesDir('watch-mode');
    const status = await $({ cwd })`rolldown -c`;
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it('should require both ROLLDOWN_WATCH and this.meta.watchMode to be true', async () => {
    const cwd = cliFixturesDir('watch-mode');
    const status = await $({ cwd })`rolldown -w -c`;
    expect(cleanStdout(status.stdout)).toMatchSnapshot();
  });

  it.each(['successful', 'failed'])('should report a finished %s watch round', async (round) => {
    const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-round-'));
    try {
      fs.cpSync(cliFixturesDir('watch-round'), cwd, { recursive: true });
      if (round === 'failed') {
        fs.writeFileSync(path.join(cwd, 'b.js'), `import './missing.js';\n`);
      }
      const controller = new AbortController();
      const child = startRolldown(['-c', '-w'], { cwd, cancelSignal: controller.signal });
      let stdout: string;
      try {
        await createStreamWaiter(child.stdout).waitFor('waiting for changes...', {
          timeout: 5_000,
        });
      } finally {
        controller.abort();
        ({ stdout } = await child);
      }
      const messages = stripAnsi(stdout)
        .split(/\r?\n/)
        .flatMap((line) => {
          const rebuilt = line.match(/Rebuilt .*?(?= in )/)?.[0];
          if (rebuilt) return [rebuilt.replaceAll('\\', '/')];
          if (line.includes('UNRESOLVED_IMPORT')) return ['UNRESOLVED_IMPORT'];
          if (/waiting for changes\.\.\./i.test(line)) return [line.trim()];
          return [];
        });
      expect(messages).toMatchSnapshot();
    } finally {
      fs.rmSync(cwd, { recursive: true, force: true });
    }
  });

  it('should report the build error before a closeBundle rejection and keep watching', async () => {
    const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-close-error-'));
    try {
      fs.writeFileSync(
        path.join(cwd, 'rolldown.config.mjs'),
        `let build = 0;
export default {
  input: 'entry.js',
  output: { dir: 'dist' },
  watch: { watcher: { usePolling: true, compareContentsForPolling: true } },
  plugins: [{
    name: 'watch-close-error',
    buildStart() {
      build++;
    },
    generateBundle() {
      if (build === 1) throw new Error('original output error');
    },
    async closeBundle() {
      if (build === 1) throw new Error('cleanup error');
    },
  }],
};`,
      );
      const entry = path.join(cwd, 'entry.js');
      fs.writeFileSync(entry, `console.log('first build');\n`);

      const controller = new AbortController();
      const child = startRolldown(['-c', '-w'], {
        cwd,
        cancelSignal: controller.signal,
        env: { ROLLDOWN_TEST: undefined },
      });
      let stderr: string;
      try {
        const stdoutWaiter = createStreamWaiter(child.stdout);
        await stdoutWaiter.waitFor('waiting for changes...', { timeout: 5_000 });
        fs.writeFileSync(entry, `console.log('second build');\n`);
        await stdoutWaiter.waitFor('Rebuilt', { timeout: 5_000 });
      } finally {
        controller.abort();
        ({ stderr } = await child);
      }
      expect(stderr).toMatch(/original output error[\s\S]*watcher on_event listener error/);
      expect(fs.readFileSync(path.join(cwd, 'dist/entry.js'), 'utf8')).toContain('second build');
    } finally {
      fs.rmSync(cwd, { recursive: true, force: true });
    }
  });

  // Windows has no SIGTERM to exit with 0 on.
  it.skipIf(process.platform === 'win32')(
    'should close with exit code 0 even when there are errors',
    async () => {
      const cwd = cliFixturesDir('watch-error');
      const controller = new AbortController();
      const child = startRolldown(['index.ts', '-d', 'dist', '-w'], {
        cwd,
        cancelSignal: controller.signal,
      });
      const stdoutWaiter = createStreamWaiter(child.stdout);
      await stdoutWaiter.waitFor('Rebuilt', { timeout: 5_000 });

      fs.writeFileSync(
        path.join(cwd, 'index.ts'),
        `import { foo } from './non-existent';\n\nconsole.log(foo);\n`,
      );
      try {
        await stdoutWaiter.waitFor('UNRESOLVED_IMPORT', { timeout: 5_000 });
        controller.abort();
        await child;
        expect([child.exitCode, child.signalCode]).toStrictEqual([0, null]);
      } finally {
        fs.writeFileSync(path.join(cwd, 'index.ts'), `var foo = '';\n\nconsole.log(foo);\n`);
      }
    },
  );
});
