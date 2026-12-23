import { expect, test, vi } from 'vitest';
import { parseCliArguments } from '../../src/cli/arguments/index';
import { logger } from '../../src/cli/logger';

test.each([
  { args: ['--', 'entry.js'], input: ['entry.js'] },
  { args: ['--', 'first.js', 'second.js'], input: ['first.js', 'second.js'] },
  { args: ['first.js', '--', 'second.js'], input: ['first.js', 'second.js'] },
  { args: ['--', '-entry.js', '--help'], input: ['-entry.js', '--help'] },
  { args: ['first.js', '--'], input: ['first.js'] },
])('preserves positional arguments after --: $args', ({ args, input }) => {
  const originalArgv = process.argv;
  try {
    process.argv = ['node', 'rolldown', ...args];
    const options = parseCliArguments();
    expect(options.input.input).toEqual(input);
    expect(options.help).toBe(false);
    expect(options.rawArgs).not.toHaveProperty('--');
  } finally {
    process.argv = originalArgv;
  }
});

test.each([
  { args: ['-e', 'a,b'], external: ['a', 'b'] },
  { args: ['-e', 'a,b', '-e', 'c'], external: ['a', 'b', 'c'] },
])('splits comma-separated `--external` values: $args', ({ args, external }) => {
  const originalArgv = process.argv;
  try {
    process.argv = ['node', 'rolldown', 'entry.js', ...args];
    expect(parseCliArguments().input.external).toEqual(external);
  } finally {
    process.argv = originalArgv;
  }
});

test('keeps every `--environment` value', () => {
  const originalArgv = process.argv;
  try {
    process.argv = ['node', 'rolldown', '-c', '--environment', 'A,B:1', '--environment', 'C:2'];
    expect(parseCliArguments().environment).toEqual(['A,B:1', 'C:2']);
  } finally {
    process.argv = originalArgv;
  }
});

test.each(['-c', 'entry.js'])('keeps custom config options in rawArgs for %s', (inputArg) => {
  const originalArgv = process.argv;
  const warn = vi.spyOn(logger, 'warn').mockImplementation(() => {});
  try {
    process.argv = [
      'node',
      'rolldown',
      inputArg,
      '--configLorem=first',
      '--config-ipsum=second',
      '--lorem',
    ];
    const { input, output, rawArgs } = parseCliArguments();
    expect(rawArgs).toMatchObject({ configLorem: 'first', configIpsum: 'second', lorem: true });
    for (const key of ['configLorem', 'configIpsum', 'lorem']) {
      expect(input).not.toHaveProperty(key);
      expect(output).not.toHaveProperty(key);
    }
    expect(warn).toHaveBeenCalledExactlyOnceWith(
      expect.stringContaining('Option `lorem` is unrecognized.'),
    );
  } finally {
    process.argv = originalArgv;
    warn.mockRestore();
  }
});

test('option names cannot pollute prototypes', () => {
  const originalArgv = process.argv;
  try {
    process.argv = [
      'node',
      'rolldown',
      'entry.js',
      '--__proto__.polluted=1',
      '--constructor.prototype.polluted=1',
      '--checks.__proto__.polluted=1',
      '--external.__proto__.polluted=1',
    ];
    parseCliArguments();
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
    expect(([] as unknown as Record<string, unknown>).polluted).toBeUndefined();
  } finally {
    process.argv = originalArgv;
    delete (Object.prototype as Record<string, unknown>).polluted;
    delete (Array.prototype as unknown as Record<string, unknown>).polluted;
  }
});
