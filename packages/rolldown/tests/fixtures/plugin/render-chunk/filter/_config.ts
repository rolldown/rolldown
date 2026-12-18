import { defineTest } from 'rolldown-tests';
import { withFilter } from 'rolldown/filter';
import { expect, vi } from 'vitest';

const renderChunkFn = vi.fn();
const renderChunkWithAddedFilter = vi.fn();
const renderChunkWithOverriddenFilter = vi.fn();

export default defineTest({
  config: {
    plugins: [
      {
        name: 'testCodeFilter',
        renderChunk: {
          filter: {
            code: {
              include: ['hello world'],
            },
          },
          handler(_) {
            renderChunkFn();
            return null;
          },
        },
      },
      withFilter(
        {
          name: 'add-render-chunk-filter',
          renderChunk: renderChunkWithAddedFilter,
        },
        { renderChunk: { code: 'hello world' } },
      ),
      withFilter(
        {
          name: 'override-render-chunk-filter',
          renderChunk: {
            filter: { code: 'hello world' },
            handler: renderChunkWithOverriddenFilter,
          },
        },
        { renderChunk: { code: 'hello' } },
      ),
    ],
  },
  afterTest: () => {
    expect(renderChunkFn).toHaveBeenCalledTimes(0);
    expect(renderChunkWithAddedFilter).toHaveBeenCalledTimes(0);
    expect(renderChunkWithOverriddenFilter).toHaveBeenCalledTimes(1);
  },
});
