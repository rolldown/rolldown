# Troubleshooting

::: info About this page
- **Read this page when** Rolldown cannot load its native binding, panics, runs slowly, or produces code that behaves differently from your source.
:::

## The native binding is missing

If Node reports `Cannot find module '@rolldown/binding-…'`, reinstall dependencies **on the machine that runs the build**, with optional dependencies enabled.
Windows and WSL need separate installs.

If the config file lives in a symlinked directory, Node.js resolves its imports from the directory’s real path and can reach a different installation.
Move the config into the project, or set `NODE_OPTIONS=--preserve-symlinks` to keep the symlink path.
With pnpm, move the config. The flag can break dependencies in pnpm’s isolated layout.

If an npm lockfile omits the binding for your platform, regenerate it from a clean install. [npm optional dependency issue](https://github.com/npm/cli/issues/4828)

On a platform without a native binary, install the WASI build.

```sh [npm]
npm install --cpu wasm32 --os wasip1-threads
```

With Yarn 4, add these settings and run `yarn install`.

```yaml [.yarnrc.yml]
supportedArchitectures:
  os: [wasip1-threads]
  cpu: [wasm32]
```

With pnpm, add `wasm32` and rerun `pnpm install`.

```yaml [pnpm-workspace.yaml]
supportedArchitectures:
  cpu: [current, wasm32]
```

Rolldown falls back to WASI when the native binding is unavailable.
Set `NAPI_RS_FORCE_WASI=error` to select WASI and surface loader failures.

To use a [binding built from source](/development-guide/building-and-running), set `NAPI_RS_NATIVE_LIBRARY_PATH` to the generated `.node` file before running the build.

## Try an unreleased fix

Choose a successful commit build from [the preview registry](https://pkg.pr.new/~/rolldown/rolldown) and install its `rolldown` URL as a dev dependency. With pnpm, preview packages that depend on URL-based binaries need `blockExoticSubdeps: false` in `pnpm-workspace.yaml`.

## A build is slow

Open `timing.md` in a [build report](/in-depth/build-report). For plugins whose hooks return nothing on most calls, check that those calls do nothing else, then [filter the hook](/in-depth/why-plugin-hook-filter).

If file access dominates the build, keep the checkout on the Linux filesystem under WSL, or on a [Dev Drive](https://learn.microsoft.com/en-us/windows/dev-drive/) on Windows 11.

For builds under CPU emulation, compare with a native builder. To diagnose a stall, try a bounded worker count for both Rolldown and Rayon.

```sh
ROLLDOWN_WORKER_THREADS=2 RAYON_NUM_THREADS=2 npm run build
```

Rolldown sizes its worker pool at one thread per CPU available to the process. On Linux the available count reflects CPU affinity and cgroup limits.

`ROLLDOWN_WORKER_THREADS` overrides `TOKIO_WORKER_THREADS` and the default count. `RAYON_NUM_THREADS` sizes the separate Rayon pool. `UV_THREADPOOL_SIZE` applies only to Node.js’s libuv pool.

### Memory stays high between builds {#memory-after-a-build}

After 500 ms without build activity, native bindings built with mimalloc ask the allocator to return unused memory to the system.
A build that used at least 128 MiB for its module ASTs also does this right after it drops them.
Set `ROLLDOWN_MEMORY_RECLAIM_DELAY` to a delay in milliseconds, or use `off` to turn off both.

## A stack trace points to generated code {#warning-sourcemap-is-likely-to-be-incorrect}

Enable [`output.sourcemap`](/reference/OutputOptions.sourcemap). If Rolldown warns that the map is likely to be incorrect, check the plugin named in the warning. Enable its map generation or return the map from its transform. [Source Maps in Plugins](/apis/plugin-api/transformations)

## A module behaves differently after bundling

Bundling can put several modules in one scope and remove the import and export statements between them.

<span id="avoid-relying-on-this-in-exported-functions"></span>

If an exported function called through `namespace.method()` reads values from `this`, pass those values as arguments.

### Avoiding direct eval {#avoiding-direct-eval}

Code inside a direct `eval` can access local bindings by name.
When bundling puts two modules in the same scope, that code can read or write a variable from the other module.
Pass the values a function needs as arguments.

### Reads before initialization (TDZ)

<span id="avoid-relying-on-temporal-dead-zone-tdz-errors"></span>

Reading a binding before its declaration, for example through a circular import, can yield a different result after bundling. Rolldown can inline constants and hoist class declarations. Break the cycle or move the read into a function called after initialization.

## Rolldown panicked {#panic-debug-info}

A panic means a bug in Rolldown, not in your project.
Report a panic with the installed version, platform, and [panic report template](https://github.com/rolldown/rolldown/issues/new?template=panic_report.yml). To include source locations in the backtrace, unpack the debug symbols for the **same version and platform** next to the installed native binary.

Releases provide symbol archives for macOS arm64, Linux x64 glibc, and Windows x64 MSVC. This example uses macOS arm64 and requires the GitHub CLI and `zstd`.

```sh
version=$(node -p "require('rolldown/package.json').version")
archive=rolldown-binding.darwin-arm64.node.debuginfo.tar.zst
binding_dir=$(node -p '
  const binding = require.resolve("@rolldown/binding-darwin-arm64", {
    paths: [require.resolve("rolldown")],
  });
  require("node:path").dirname(binding);
')

gh release download "v$version" \
  --repo rolldown/rolldown \
  --pattern "$archive"
zstd -dc "$archive" | tar -xf - -C "$binding_dir"
RUST_BACKTRACE=1 npx rolldown -c
```

For Linux or Windows, substitute `linux-x64-gnu` or `win32-x64-msvc` in both the archive and package names. Reinstalling the binding can remove the unpacked symbols.
