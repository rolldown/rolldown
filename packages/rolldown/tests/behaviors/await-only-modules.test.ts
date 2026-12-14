import { execFileSync } from 'node:child_process';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';

test.each([
  {
    name: 'waits for the module before running its static importer',
    entry: `
      import './await-only.js';
      console.log('entry');
      import('./await-only.js').then((ns) => console.log(JSON.stringify(Object.keys(ns))));
    `,
    dependency: `
      console.log('start');
      await 0;
      await 0;
      console.log('end');
    `,
    expected: ['start', 'end', 'entry', '[]'],
  },
  {
    name: 'rejects every dynamic import after evaluation fails',
    entry: `
      function load() {
        return import('./await-only.js').then(
          () => console.log('resolved'),
          (error) => console.log(error.message),
        );
      }
      load().then(load);
    `,
    dependency: `
      console.log('start');
      await 0;
      throw new Error('evaluation failed');
    `,
    expected: ['start', 'evaluation failed', 'evaluation failed'],
  },
])('$name with code splitting disabled', async ({ entry, dependency, expected }) => {
  const sources: Record<string, string> = {
    './entry.js': entry,
    './await-only.js': dependency,
  };
  const bundle = await rolldown({
    input: './entry.js',
    plugins: [virtualPlugin(sources)],
  });
  try {
    const {
      output: [chunk],
    } = await bundle.generate({ codeSplitting: false, format: 'esm' });
    const stdout = execFileSync(process.execPath, ['--input-type=module'], {
      input: chunk.code,
      encoding: 'utf8',
      timeout: 5_000,
    });
    expect(stdout.trim().split(/\r?\n/)).toEqual(expected);
  } finally {
    await bundle.close();
  }
});
