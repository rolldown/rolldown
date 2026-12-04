# Troubleshooting

## The native binding is missing

If Node reports `Cannot find module '@rolldown/binding-…'`, reinstall dependencies **on the machine that runs the build**, with optional dependencies enabled. Windows and WSL need separate installs. If a shared config lives in a symlinked directory, check which installation it resolves.

If an npm lockfile omits the binding for your platform, regenerate it from a clean install. [npm optional dependency issue](https://github.com/npm/cli/issues/4828)

On a platform without a native binary, add the WASI build. For pnpm, add `wasm32` and rerun `pnpm install`.

```yaml [pnpm-workspace.yaml]
supportedArchitectures:
  cpu: [current, wasm32]
```

Rolldown falls back to WASI when the native binding is unavailable. Set `NAPI_RS_FORCE_WASI=error` to explicitly select WASI and surface loader failures.

## Try an unreleased fix

Choose a successful commit build from [the preview registry](https://pkg.pr.new/~/rolldown/rolldown) and install its `rolldown` URL as a dev dependency. With pnpm, preview packages that depend on URL-based binaries need `blockExoticSubdeps: false` in `pnpm-workspace.yaml`.

## A build is slow

Open `timing.md` in a [build report](/in-depth/build-report). For plugins with many no-op calls, [filter the hook](/in-depth/why-plugin-hook-filter). If file access dominates a WSL build, keep the checkout on the Linux filesystem.

For builds under CPU emulation, compare with a native builder. To diagnose a stall, try a bounded worker count for both Rolldown and Rayon.

```sh
ROLLDOWN_WORKER_THREADS=2 RAYON_NUM_THREADS=2 npm run build
```

## A stack trace points to generated code {#warning-sourcemap-is-likely-to-be-incorrect}

Enable [`output.sourcemap`](/reference/OutputOptions.sourcemap). If Rolldown warns that the map is likely to be incorrect, check the plugin named in the warning. Enable its map generation or return the map from its transform. [Source Maps in Plugins](/apis/plugin-api/transformations)

## A module behaves differently after bundling

### Avoiding direct eval {#avoiding-direct-eval}

Code inside a direct `eval` can access local bindings by name. Bundling can rename or combine those scopes. Pass the values a function needs as arguments.

### Namespace methods

An exported function called through `namespace.method()` should take its inputs explicitly if it depends on the namespace as `this`.

### Initialization cycles

Reading a binding before its declaration can yield a different result after bundling. Rolldown can inline constants and hoist class declarations. Break the cycle or move the read into a function called after initialization.

## An import stopped resolving

Check the target [platform and package conditions](./resolution), whether the importer belongs to the expected `tsconfig.json`, and whether an [`external`](/reference/InputOptions.external) rule intercepted the raw import before the resolver ran.

## Rolldown panicked {#panic-debug-info}

Report a panic with the installed version, platform, and [panic report template](https://github.com/rolldown/rolldown/issues/new?template=panic_report.yml). To include source locations in the backtrace, unpack the debug symbols for the **same version and platform** next to the installed native binary.

Releases provide symbol archives for macOS arm64, Linux x64 glibc, and Windows x64 MSVC. This example uses macOS arm64 and requires the GitHub CLI and `zstd`.

```sh
version=$(node -p "require('rolldown/package.json').version")
archive=rolldown-binding.darwin-arm64.node.debuginfo.tar.zst
binding_dir=$(node -p "require('node:path').dirname(require.resolve('@rolldown/binding-darwin-arm64', { paths: [require.resolve('rolldown')] }))")

gh release download "v$version" --repo rolldown/rolldown --pattern "$archive"
zstd -dc "$archive" | tar -xf - -C "$binding_dir"
RUST_BACKTRACE=1 npx rolldown -c
```

For Linux or Windows, substitute `linux-x64-gnu` or `win32-x64-msvc` in both the archive and package names. Reinstalling the binding can remove the unpacked symbols.
