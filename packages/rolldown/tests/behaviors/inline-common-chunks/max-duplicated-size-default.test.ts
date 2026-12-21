import { describe, test } from 'vitest';
import {
  buildBoth,
  compareRoots,
  expectInlined,
  expectKeptAsFile,
  type CaseOptions,
} from '../../src/inline-common-chunks/harness';

// Three entries share `shared.js`, so inlining prints two copies beyond the first.
function options(payloadSize: number): CaseOptions {
  const entry = (name: string) =>
    `import { payload } from './shared.js'; globalThis.__log('${name}', payload.length);`;
  return {
    input: { a: './a.js', b: './b.js', c: './c.js' },
    modules: {
      './shared.js': `export const payload = ${JSON.stringify('x'.repeat(payloadSize))};`,
      './a.js': entry('a'),
      './b.js': entry('b'),
      './c.js': entry('c'),
    },
  };
}

describe('inlineChunks maxDuplicatedSize default', () => {
  test('inlines a chunk whose extra copies stay under 50 KiB', async () => {
    const pair = await buildBoth('max-duplicated-size-default-under', {
      ...options(24 * 1024),
      inline: { maxSize: Infinity },
    });
    expectInlined(pair, 'shared.js');
    compareRoots(pair);
  });

  test('keeps a chunk as a file once its extra copies reach 50 KiB', async () => {
    const pair = await buildBoth('max-duplicated-size-default-over', {
      ...options(26 * 1024),
      inline: { maxSize: Infinity },
    });
    expectKeptAsFile(pair, 'shared.js');
    compareRoots(pair);
  });

  test('an explicit Infinity removes the limit', async () => {
    const pair = await buildBoth('max-duplicated-size-infinity', {
      ...options(26 * 1024),
      inline: { maxSize: Infinity, maxDuplicatedSize: Infinity },
    });
    expectInlined(pair, 'shared.js');
    compareRoots(pair);
  });
});
