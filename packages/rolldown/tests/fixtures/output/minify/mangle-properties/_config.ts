import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping';
import { defineTest } from 'rolldown-tests';
import { getLocation, getOutputChunk } from 'rolldown-tests/utils';
import { expect } from 'vitest';

const minify = { mangleProps: { include: /^_/ } };

export default defineTest({
  config: {
    output: [
      { minify, sourcemap: true },
      {
        minify,
        format: 'cjs',
        entryFileNames: '[name].cjs',
        chunkFileNames: '[name].cjs',
        minifyInternalExports: false,
      },
    ],
  },
  async afterTest([output]) {
    const esm = await import('./dist/main.js' as string);
    const cjs = await import('./dist/main.cjs' as string);
    for (const { run } of [esm, cjs]) {
      expect(await run()).toEqual([10, 'EUR', 2, 'untouched']);
    }

    const { code, map } = getOutputChunk(output).find((chunk) => chunk.isDynamicEntry)!;
    const prices = getLocation(code, code.indexOf(`.${output.mangleCache!._prices}`) + 1);
    expect(
      originalPositionFor(new TraceMap(JSON.parse(JSON.stringify(map))), prices),
    ).toMatchObject({ line: 7, name: '_prices' });
  },
});
