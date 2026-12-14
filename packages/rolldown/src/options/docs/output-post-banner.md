#### Examples

##### Adding build info

```js
import pkg from './package.json' with { type: 'json' };
import { execSync } from 'node:child_process';

const gitHash = execSync('git rev-parse --short HEAD').toString().trim();

export default {
  output: {
    minify: true,
    postBanner: `/* ${pkg.name}@${pkg.version} (${gitHash}) */`,
  },
};
```

##### Adding a V8 compile hint to a startup chunk

Chrome compiles every function in a file at load time when the file starts with the [explicit compile hint](https://v8.dev/blog/explicit-compile-hints) `//# allFunctionsCalledOnLoad`.

Add it only to the chunk that runs at startup, since compiling unused functions costs time and memory.

Unlike `banner`, `postBanner` is added after minification, so the minifier doesn't remove the comment.

```js
export default {
  input: { startup: './src/startup.js', app: './src/app.js' },
  output: {
    postBanner: (chunk) => (chunk.name === 'startup' ? '//# allFunctionsCalledOnLoad' : ''),
  },
};
```
