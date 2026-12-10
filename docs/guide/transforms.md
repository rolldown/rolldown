# <span id="typescript-and-jsx">Source Transforms</span> {#source-transforms}

::: info About this page
- **Read this page when** you bundle TypeScript or JSX, target an older runtime, or replace constants and remove debug code at build time.
:::

You can bundle TypeScript and JSX source without compiling it first.
Rolldown strips TypeScript annotations as it bundles.
Run `tsc --noEmit` separately to check types.

## Compile JSX and TypeScript

Install `react` for the JSX runtime.
If you also type-check this component with TypeScript, install `@types/react` as a dev dependency.
Select the automatic JSX runtime in the project’s `tsconfig.json`.

```json [tsconfig.json]
{
  "compilerOptions": {
    "jsx": "react-jsx",
    "module": "esnext",
    "moduleResolution": "bundler"
  },
  "include": ["src"]
}
```

```tsx [src/WordCount.tsx]
import { countWords } from './words';

export function WordCount({ text }: { text: string }) {
  return <output>{countWords(text)} words</output>;
}
```

The component imports `countWords` from the [Getting Started](./getting-started) project.
Use `src/WordCount.tsx` as an entry. Rolldown turns the JSX into calls to the React runtime.
When publishing this component, keep the runtime with the consumer’s copy of React.
See [Building a Library](./libraries).

## Set a syntax target

Without a target, Rolldown keeps newer JavaScript syntax as you wrote it.
Set [`transform.target`](/reference/InputOptions.transform#target) to lower syntax for your oldest supported runtime. For example, with `es2019` Rolldown lowers optional chaining. Provide polyfills separately for missing APIs such as `Array.fromAsync`.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  transform: { target: 'es2019' },
});
```

Rolldown’s generated helpers can use ES2015 syntax even with the `'es5'` generated-code preset. If you need ES5 output, a separate tool must lower the final JavaScript. [Generated code options](/reference/OutputOptions.generatedCode)

## <span id="replace-a-build-time-constant">Replace constants and remove debug statements</span> {#replace-constants-and-remove-debug-statements}

Some code should change from build to build, such as a version string or logging you want only in development.
Set a global identifier or a property access to a JavaScript expression with [`transform.define`](/reference/InputOptions.transform#define). Use `JSON.stringify` for a string literal.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  transform: {
    define: { __NOTES_VERSION__: JSON.stringify('1.2.0') },
    dropLabels: ['TRACE'],
  },
});
```

```ts [src/main.ts]
declare const __NOTES_VERSION__: string;

TRACE: console.log('Starting notes');
console.log(__NOTES_VERSION__);
```

The bundle prints `1.2.0`. [`transform.dropLabels`](/reference/InputOptions.transform#droplabels) removes the labeled statement, including its arguments. Put only development work inside a label you plan to drop.

Use [the replace plugin](/builtin-plugins/replace) to replace text inside a string.
