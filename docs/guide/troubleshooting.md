# Troubleshooting

## Performance

Performance is a primary goal for Rolldown. However, build performance isn't solely determined by Rolldown itself. It's also significantly affected by the environment it runs in and the plugins used.

While we continuously strive to improve Rolldown to minimize these external factors, there are inherent limitations and areas where optimizations are still ongoing. This guide provides insights into potential bottlenecks and how you can mitigate them.

### Environment

The operating system and its configuration can impact build times, particularly file system operations.

#### Windows

File system access on Windows is generally slower compared to other operating systems like macOS or Linux. Especially, antivirus software can make this much worse. But even without interference from antivirus programs, baseline file system performance tends to be slower. It is 3 times slower than macOS and 10 times slower than Linux. This becomes a bottleneck when most of the transforms are done without a plugin.

To improve performance on Windows, consider using alternative file system environments:

1. [**Dev Drive**](https://learn.microsoft.com/en-us/windows/dev-drive/): A newer Windows feature designed for developer workloads, using the Resilient File System (ReFS). Using a Dev Drive can lead to a **2x to 3x speedup** compared to the standard Windows NTFS file system for file system operations.
2. [**Windows Subsystem for Linux (WSL)**](https://learn.microsoft.com/en-us/windows/wsl/): WSL lets Linux environment to run on Windows easily, which offers significantly better file system performance. Placing your project files and running the build process within WSL can result in speedups of around **10x** compared to the standard Windows NTFS file system for file system operations.

:::details Benchmark Reference

The benchmark script used is described in this blog post ([How fast can you open 1000 files?](https://lemire.me/blog/2025/03/01/how-fast-can-you-open-1000-files/)).

The results were:

|    File System / Threads |     1 |     2 |     4 |     8 |    16 |
| -----------------------: | ----: | ----: | ----: | ----: | ----: |
|             Windows NTFS | 286ms | 153ms |  85ms | 106ms | 110ms |
| Windows Dev Drive (ReFS) | 124ms |  67ms |  35ms |  48ms |  55ms |
|               WSL (ext4) |  24ms |  13ms | 7.8ms | 9.0ms |  13ms |

The benchmark was ran on the following environment:

- OS: Windows 11 Pro 23H2 22631.5189
- CPU: AMD Ryzen 9 5900X
- Memory: DDR4-3600 32GB
- SSD: Western Digital Black SN850X 1TB

:::

<!-- Maybe write about macOS as well? -->

#### Containers and CPU emulation

Rolldown's native runtime uses 1.5 times the smaller of the physical CPU count and the parallelism available to the process, rounded down, and at least 2 workers. On Linux, available parallelism accounts for CPU affinity and cgroup CPU quotas. This prevents a container from sizing its runtime from the host's unrestricted physical CPU count.

When building under CPU emulation such as QEMU, reducing concurrency can help diagnose stalls or excessive overhead:

```sh
ROLLDOWN_WORKER_THREADS=2 RAYON_NUM_THREADS=2 npm run build
```

Set these variables before starting the process; the binding reads them once when it loads. The native runtime uses the first valid positive integer from `ROLLDOWN_WORKER_THREADS`, then `TOKIO_WORKER_THREADS`, before computing its default. Explicit overrides are not capped by CPU availability; they are raised to 2 and capped at 256. Rolldown's async tasks, blocking file reads and parallel stages share these workers. `RAYON_NUM_THREADS` sizes Rayon's global pool, which serves parallel work started outside Rolldown's runtime and may also affect other Rust-based plugins in the same process. `UV_THREADPOOL_SIZE` controls Node.js's separate libuv pool, not Rolldown's runtime.

Prefer running the build on the builder's native architecture when possible. A successful build with reduced concurrency does not by itself identify the cause of a hang; include the exact dependency versions, container image, emulator version, CPU limits, and reproduction when reporting one.

#### Memory after a build

When Rolldown is idle, it gives the memory it no longer uses back to the operating system. This happens 0.5 seconds after the last build ends or the last output is collected, and never starts while a build runs. The next build takes that memory back from the operating system, which costs some CPU time.

`ROLLDOWN_MEMORY_RECLAIM_DELAY` changes this. A number sets the idle time in milliseconds, 500 by default. `off` turns the cleanup off.

```sh
ROLLDOWN_MEMORY_RECLAIM_DELAY=off npm run build
```

Set it before starting the process. It only works on Linux, macOS, Windows, FreeBSD and Android.

### Plugins

Plugins extend Rolldown's functionality, but can also introduce performance overhead. To see plugin timings for `resolveId`, `load`, `transform` and `renderChunk`, turn on the [build report](/in-depth/build-report) and read its `timing.md`.

#### Plugin Hook Filters

Rolldown provides a feature called **Plugin Hook Filters**. This allows you to specify precisely which modules a plugin hook should process, reducing the communication overhead between JavaScript and Rust. For detailed information on how filters work internally, refer to the [Hook Filters](/apis/plugin-api/hook-filters) page.

The `timing.md` file of the [build report](/in-depth/build-report#files) lists the hooks that did no work. Those hooks are the first candidates for a filter.

If you are a plugin user and the plugin you use does not have hook filters specified, you can apply them by using the `withFilter` utility function exported by Rolldown.

```js
import yaml from '@rollup/plugin-yaml';
import { defineConfig } from 'rolldown';
import { withFilter } from 'rolldown/filter';

export default defineConfig({
  plugins: [
    // Run the transform hook of the `yaml` plugin only for modules which end in `.yaml`
    withFilter(yaml({/*...*/}), { transform: { id: /\.yaml$/ } }),
  ],
});
```

#### Leverage Built-in Features

Rolldown includes several built-in features designed for efficiency. Where possible, prefer using these native capabilities over external Rollup plugins that perform similar tasks. Relying on built-in functionality often means the processing happens entirely within Rust, allowing to process in parallel.

Check the [Rolldown Features](/guide/notable-features) page for capabilities that does not exist in Rollup.

For example, the following common Rollup plugins may be replaced with Rolldown's built-in features:

- `@rollup/plugin-alias`: [`resolve.alias`](/reference/InputOptions.resolve#alias) option
- `@rollup/plugin-commonjs`: supported out of the box
- `@rollup/plugin-inject`: [`inject`](/guide/notable-features#inject) option
- `@rollup/plugin-replace`: [`replacePlugin`](/builtin-plugins/replace)
- `@rollup/plugin-node-resolve`: supported out of the box
- `@rollup/plugin-json`: supported out of the box
- `@rollup/plugin-swc`, `@rollup/plugin-babel`, `@rollup/plugin-sucrase`: supported out of the box via Oxc (complex configurations might still require the plugin)
- `@rollup/plugin-terser`: `output.minify` option

<!--
experimental plugins (do we want to document these?)

- `@rollup/plugin-dynamic-import-vars`: `import { viteDynamicImportVarsPlugin } from 'rolldown/experimental'`

-->

## Avoiding Direct `eval`

The `eval()` function evaluates a string of JavaScript code. `eval()` calls have two modes: direct eval and indirect eval. Direct eval refers to the case where the global `eval` function is called directly. Differently from indirect eval, direct eval allows the passed string to access the local scope variables of the caller.

Direct eval is problematic when bundling the code for many reasons:

- Rolldown applies an optimization called "scope hoisting" that puts multiple files into a single scope. However, this means code evaluated by direct `eval` can read and write variables in a different file in the bundle! This is a correctness issue because the evaluated code may try to access a global variable but may accidentally access a private variable with the same name from another file instead. **It can potentially even be a security issue** if a private variable in another file has sensitive data.
- Rolldown may rename some variables in the bundle to avoid name collisions. While this is not a problem when not using direct eval, it is a problem for direct eval because the code evaluated by direct eval may try to reference the renamed variables by the original name.
- Minifiers avoid mangling variable names that may be referenced from the direct eval code for correctness. There are also other optimizations prevented by direct eval. This means the output code would not be reduced efficiently.

Luckily, it is usually easy to avoid using direct eval. There are two commonly-used alternatives that avoid all of the drawbacks mentioned above:

- `(0, eval)('x')`

  This is most common way to use indirect eval. There are also other ways to trigger indirect eval. For example, `var eval2 = eval; eval2('x')` and `[eval][0]('x')` and `window.eval('x')` are all indirect eval calls. When you use indirect eval, the code is evaluated in the global scope instead of in the inline scope of the caller.

- `new Function('x')`

  This constructs a new function object at run-time. It is as if you wrote `function() { x }` in the global scope except that `x` can be an arbitrary string of code. This form is sometimes convenient because you can add arguments to the function, and use those arguments to expose variables to the evaluated code. For example, `(new Function('env', 'x'))(someEnv)` is as if you wrote `(function(env) { x })(someEnv)`. This is often a sufficient alternative for direct `eval` when the evaluated code needs to access local variables because you can pass the local variables in as arguments.

## Avoid relying on `this` in exported functions

In JavaScript, `this` is a special variable that is bound to a different value normally depending on how the function is called. For example, when the function is called as a method on an object, the `this` variable is bound to the object.

```js
const obj = {
  method() {
    console.log(this); // `this` is `obj` here
  },
};
obj.method();
```

Similar to this, when a function is exported from a module and is called via a module namespace object, based on the ECMAScript spec, the `this` variable is bound to the module namespace object.

```js
// imported.js
export function method() {
  console.log(this); // `this` is the module namespace object of `imported.js` here
}

// main.js
import * as namespace from './imported.js';
namespace.method();
```

However, **Rolldown does not necessarily preserve the value of `this`** for this case. For this reason, it is recommended to avoid relying on `this` in exported functions. That said, this behavior is common across most bundlers and would not be a problem in practice.

The reason for this behavior is because preserving the value of `this` limits the possibilities of tree-shaking. For example, if the `this` variable needs to be bound to the module namespace object, all the exports in that module cannot be tree-shaken even if they are not used through the `import`s.

::: tip A similar issue when outputting your code as CJS

Similar to the issue described above, Rolldown does not necessarily preserve the value of `this` of exported functions when outputting your code as CJS. In this case, `this` that should be `undefined` may be bound to the `module.exports` object instead.

:::

## Avoid relying on Temporal Dead Zone (TDZ) errors

In ECMAScript, `let`, `const`, and `class` declarations create a binding that exists from the start of its scope but is uninitialized until the declaration itself is evaluated. Reading the binding during this window, even via `typeof`, throws a `ReferenceError`. This window is known as the "Temporal Dead Zone (TDZ)".

```js
typeof x; // ReferenceError: Cannot access 'x' before initialization
let x = 1;
```

However, **Rolldown does not necessarily preserve TDZ semantics**, for a mix of correctness and performance reasons. Code that relies on a TDZ access throwing may behave differently in the bundled output, and should be avoided.

For example, Rolldown always rewrites a module top-level `class X {}` to `var X = class {}` so that the binding can be hoisted alongside other top-level declarations. As a result, the binding is observable as `undefined` (rather than throwing) before the declaration is reached. Setting [`output.topLevelVar`](/reference/OutputOptions.topLevelVar) to `true` extends the same rewriting to top-level `let` and `const`.

```js
// In ESM, this throws ReferenceError.
// In Rolldown's bundled output, `typeof X` evaluates to `"undefined"`.
console.log(typeof X);
class X {}
```

As another example, Rolldown may inline exported `const` values at their use sites, even across an import cycle. When the cycle causes the constant to be read before its declaration runs, ESM would throw, but Rolldown returns the inlined value instead.

::: code-group

```js [entry.js]
import './constants.js';
```

```js [constants.js]
export const foo = 123;
export function bar() {
  return foo;
}
import './cycle.js';
```

```js [cycle.js]
import { bar } from './constants.js';
// In ESM, `bar()` throws ReferenceError because `foo` is in TDZ.
// In Rolldown's bundled output, `bar()` returns `123`.
console.log(bar());
```

:::

## Warning: "Sourcemap is likely to be incorrect"

You'll see this warning if you generate a sourcemap with your bundle ([`sourcemap: true`](/reference/OutputOptions.sourcemap) or `sourcemap: 'inline'`) but you're using one or more plugins that transformed code without generating a sourcemap for the transformation.

Usually, a plugin will only omit the sourcemap if it (the plugin, not the bundle) was configured with `sourcemap: false` - so all you need to do is change that. If the plugin doesn't generate a sourcemap, consider raising an issue with the plugin author.

## Error: "Cannot find module '@rolldown/binding-...'"

This error means Node.js found the `rolldown` package but not the platform-specific native package. It is usually caused by a known npm bug with optional dependencies ([npm/cli#4828](https://github.com/npm/cli/issues/4828)); if you installed with npm, removing `node_modules` and `package-lock.json` and reinstalling fixes it.

It can also happen when the config file lives in a symlinked directory that points into another project, for example one shared between Windows and WSL ([#9854](https://github.com/rolldown/rolldown/issues/9854)). Node.js resolves the config to its real path before resolving its imports, so `import ... from 'rolldown'` can pick up a `node_modules` installed for a different platform. Keep the config outside the symlinked directory, or run with the `NODE_OPTIONS=--preserve-symlinks` environment variable set (not compatible with pnpm, whose `node_modules` layout relies on symlinks).

## Error: "Rolldown panicked" {#panic-debug-info}

A panic is always a bug in Rolldown. Report it with the [panic report template](https://github.com/rolldown/rolldown/issues/new?template=panic_report.yml).

The release build strips the published binding, so the backtrace shows no file names and no line numbers. `RUST_BACKTRACE=1` does not add them:

```text
Rolldown panicked. This is a bug in Rolldown, not your code.

thread '<unnamed>' panicked at crates/rolldown/src/some_file.rs:42:5:
called `Option::unwrap()` on a `None` value
stack backtrace:
note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose backtrace.
```

Each release attaches the debug info of the binding as a separate archive. Put that archive next to the `.node` file. The backtrace then shows the missing frames. Rust finds the unpacked file automatically, so you need no other setting.

Three platforms have an archive:

| Platform          | Binding package                    | Archive                                                  |
| ----------------- | ---------------------------------- | -------------------------------------------------------- |
| Linux x64 (glibc) | `@rolldown/binding-linux-x64-gnu`  | `rolldown-binding.linux-x64-gnu.node.debuginfo.tar.zst`  |
| macOS arm64       | `@rolldown/binding-darwin-arm64`   | `rolldown-binding.darwin-arm64.node.debuginfo.tar.zst`   |
| Windows x64       | `@rolldown/binding-win32-x64-msvc` | `rolldown-binding.win32-x64-msvc.node.debuginfo.tar.zst` |

The steps below use macOS arm64. Replace the names for your platform.

```sh
# 1. Read the installed version.
node -p "require('rolldown/package.json').version"

# 2. Download the archive from the release with that version.
gh release download v1.2.3 --repo rolldown/rolldown \
  --pattern 'rolldown-binding.darwin-arm64.node.debuginfo.tar.zst'

# 3. Decompress the archive, then unpack it into the binding package.
zstd -d rolldown-binding.darwin-arm64.node.debuginfo.tar.zst
tar -xf rolldown-binding.darwin-arm64.node.debuginfo.tar \
  -C node_modules/@rolldown/binding-darwin-arm64/

# 4. Run the build again.
RUST_BACKTRACE=1 npx rolldown -c
```

Step 3 needs the `zstd` command. Most package managers provide it, for example `brew install zstd` or `apt install zstd`.

You can also do step 2 in a browser:

1. Open the [releases page](https://github.com/rolldown/rolldown/releases).
2. Find the tag with the same version.
3. Download the archive from the assets of that tag.

Each frame now shows a source file and a line number. Paste this backtrace into the issue:

```text
stack backtrace:
   0: rust_begin_unwind
             at /rustc/<hash>/library/std/src/panicking.rs:679:5
   1: core::panicking::panic_fmt
             at /rustc/<hash>/library/core/src/panicking.rs:80:14
   2: rolldown::some_module::some_function
             at ./crates/rolldown/src/some_file.rs:42:5
```

::: tip
The next `npm install` replaces the binding package and deletes the unpacked file. Unpack the archive again after each install.
:::
