import type { ExperimentalInlineCommonChunksOptions, InlineChunksOptions } from 'rolldown';
import { expectTypeOf, test } from 'vitest';

test('both inline chunks option types are exported', () => {
  expectTypeOf<ExperimentalInlineCommonChunksOptions>().toEqualTypeOf<InlineChunksOptions>();
});
