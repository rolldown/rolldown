# Prebuilt binding targets

Rolldown publishes platform-specific Node bindings so installing the JavaScript package normally requires no Rust toolchain. The target list covers the main Node desktop and server platforms, additional mobile and Linux environments, and a portable WASI build.

The table groups Rolldown’s release targets by the [Node 24.22.3 platform list](https://github.com/nodejs/node/blob/v24.22.3/BUILDING.md#platform-list), for a fixed reference point. The tiers describe upstream Node support. The [package manifest](../../packages/rolldown/package.json) lists the targets Rolldown packages, and the [release workflow](../../.github/workflows/reusable-release-build.yml) builds them, including FreeBSD in its own job.

| Node tier                   | Rolldown targets                                                                                                                                                                             |
| --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Tier 1                      | Linux glibc (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`), Windows x64 (`x86_64-pc-windows-msvc`), macOS Intel and Apple silicon (`x86_64-apple-darwin`, `aarch64-apple-darwin`) |
| Tier 2                      | Windows arm64 (`aarch64-pc-windows-msvc`), Linux glibc on IBM Z and POWER (`s390x-unknown-linux-gnu`, `powerpc64le-unknown-linux-gnu`)                                                       |
| Experimental                | Linux x64 musl (`x86_64-unknown-linux-musl`), Linux armv7 glibc (`armv7-unknown-linux-gnueabihf`), FreeBSD x64 (`x86_64-unknown-freebsd`), OpenHarmony arm64 (`aarch64-unknown-linux-ohos`)  |
| Additional Rolldown targets | Linux arm64 musl (`aarch64-unknown-linux-musl`), Android (`aarch64-linux-android`, `armv7-linux-androideabi`), WebAssembly/WASI (`wasm32-wasip1-threads`)                                    |

For installation help when no native binding is available, see [Troubleshooting](../../docs/guide/troubleshooting.md#the-native-binding-is-missing).
