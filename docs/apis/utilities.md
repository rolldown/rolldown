# Working with a Single File

Import from `rolldown/utils` when a tool needs to parse, transform, or minify a source string. These functions operate on the supplied file. Its imports stay available for a later build step.

## Transform TypeScript in memory

```js
import { transform } from 'rolldown/utils';

const source = 'export const words = (text: string) => text.trim().split(/\\s+/)';
const result = await transform('words.ts', source, { sourcemap: true });

if (result.errors.length) throw new Error(result.errors[0].message);
console.log(result.code);
```

The standalone transform API is experimental. The filename selects the parser, so use `.tsx` for TypeScript containing JSX. The result contains JavaScript and, when requested, a source map. Use `transformSync` in a synchronous pipeline.

## Inspect imports

```js
import { parseSync } from 'rolldown/utils';

const { program, errors } = parseSync('main.ts', "import { countWords } from './words'");
if (errors.length) throw new Error(errors[0].message);

for (const statement of program.body) {
  if (statement.type === 'ImportDeclaration') console.log(statement.source.value);
}
```

This prints `./words` without resolving the import or reading another file. Use [`Visitor`](/reference/Class.Visitor) to visit nodes nested inside the program. The experimental [`minify`](/reference/Function.minify) and `minifySync` utilities take JavaScript source and return compact code.
