import type { PluginContext } from 'rolldown';
import type { ParserOptions as ParseAstParserOptions } from 'rolldown/parseAst';
import type { ParserOptions } from 'rolldown/utils';
import { expectTypeOf, test } from 'vitest';

test('parser options expose `rawTransfer`', () => {
  expectTypeOf<ParserOptions['rawTransfer']>().toEqualTypeOf<boolean | undefined>();
  expectTypeOf<ParseAstParserOptions['rawTransfer']>().toEqualTypeOf<boolean | undefined>();
  expectTypeOf<NonNullable<Parameters<PluginContext['parse']>[1]>['rawTransfer']>().toEqualTypeOf<
    boolean | undefined
  >();
});
