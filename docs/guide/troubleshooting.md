# Troubleshooting

## The native binding is missing

If Node reports `Cannot find module '@rolldown/binding-…'`, reinstall dependencies **on the machine that runs the build**, with optional dependencies enabled.
Windows and WSL need separate installs.

If a config file lives in a symlinked directory, Node.js normally resolves its dependencies from the directory’s real path.
Move the config into the project or use `NODE_OPTIONS=--preserve-symlinks` to keep the symlink path.
With pnpm’s isolated layout, moving the config avoids breaking dependencies that rely on pnpm’s symlinks.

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

Open `timing.md` in a [build report](/in-depth/build-report). For plugins with many no-op calls, [filter the hook](/in-depth/why-plugin-hook-filter). If file access dominates a WSL build, keep the checkout on the Linux filesystem.

On Windows 11, try moving the checkout to a [Dev Drive](https://learn.microsoft.com/en-us/windows/dev-drive/) if file access dominates the build.

For builds under CPU emulation, compare with a native builder. To diagnose a stall, try a bounded worker count for both Rolldown and Rayon.

```sh
ROLLDOWN_WORKER_THREADS=2 RAYON_NUM_THREADS=2 npm run build
```

By default, the number of Rolldown workers is 1.5 times the smaller of the physical CPU count and the parallelism available to the process, rounded down.
On Linux, available parallelism accounts for CPU affinity and cgroup limits.

Set `ROLLDOWN_WORKER_THREADS` before starting the process to override `TOKIO_WORKER_THREADS` and the default worker count.
`RAYON_NUM_THREADS` configures the separate Rayon pool used by parallel Rust work.
`UV_THREADPOOL_SIZE` applies only to Node.js’s libuv pool.

### Memory after a build

Native builds that use mimalloc reclaim memory after 500 ms of build inactivity.
Set `ROLLDOWN_MEMORY_RECLAIM_DELAY` to a delay in milliseconds, or use `off` to disable reclamation.

## A stack trace points to generated code {#warning-sourcemap-is-likely-to-be-incorrect}

Enable [`output.sourcemap`](/reference/OutputOptions.sourcemap). If Rolldown warns that the map is likely to be incorrect, check the plugin named in the warning. Enable its map generation or return the map from its transform. [Source Maps in Plugins](/apis/plugin-api/transformations)

## A module behaves differently after bundling

<span id="avoid-relying-on-this-in-exported-functions"></span>

If an exported function called through `namespace.method()` reads values from `this`, pass those values as arguments.

### Avoiding direct eval {#avoiding-direct-eval}

Code inside a direct `eval` can access local bindings by name.
When bundling puts two modules in the same scope, that code can read or write a variable from the other module.
Pass the values a function needs as arguments.

### Reads before initialization (TDZ)

<span id="avoid-relying-on-temporal-dead-zone-tdz-errors"></span>

Reading a binding before its declaration can yield a different result after bundling. Rolldown can inline constants and hoist class declarations. Break the cycle or move the read into a function called after initialization.

## Rolldown panicked {#panic-debug-info}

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
