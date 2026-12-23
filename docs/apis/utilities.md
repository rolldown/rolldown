# Working with a Single File

Use `rolldown/utils` to parse, transform, or minify one source string without resolving its imports.

To minify JavaScript, use the experimental [`minify`](/reference/Function.minify) or `minifySync`.

## Transform TypeScript in memory

```js
import { transform } from 'rolldown/utils';

const source = `
  export const words = (text: string) =>
    text.trim().split(/\\s+/);
`;
const options = { sourcemap: true };
const result = await transform('words.ts', source, options);

if (result.errors.length) throw new Error(result.errors[0].message);
console.log(result.code);
```

The standalone transform API is experimental. The filename selects the parser, so use `.tsx` for TypeScript containing JSX. The result contains JavaScript and, when requested, a source map. Use `transformSync` in a synchronous pipeline.

## Inspect imports

```js
import { parseSync } from 'rolldown/utils';

const source = "import { countWords } from './words'";
const { program, errors } = parseSync('main.ts', source);
if (errors.length) throw new Error(errors[0].message);

for (const statement of program.body) {
  if (statement.type !== 'ImportDeclaration') continue;
  console.log(statement.source.value);
}
```

This prints `./words`.
Use [`Visitor`](/reference/Class.Visitor) to visit nodes nested inside the program.
