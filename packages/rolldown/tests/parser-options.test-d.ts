import type { PluginContext } from 'rolldown';
import type { ParserOptions as ParseAstParserOptions } from 'rolldown/parseAst';
import type { ParserOptions } from 'rolldown/utils';
import { expectTypeOf, test } from 'vitest';

// The parse functions always deserialize JSON, so `oxc-parser`'s `rawTransfer` would be a no-op.
test('parser options do not expose `rawTransfer`', () => {
  expectTypeOf<ParserOptions>().not.toHaveProperty('rawTransfer');
  expectTypeOf<ParseAstParserOptions>().not.toHaveProperty('rawTransfer');
  expectTypeOf<NonNullable<Parameters<PluginContext['parse']>[1]>>().not.toHaveProperty(
    'rawTransfer',
  );
});
