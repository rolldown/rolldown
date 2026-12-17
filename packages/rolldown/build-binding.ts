import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { createBuildCommand, NapiCli } from '@napi-rs/cli';
import { globSync } from 'glob';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SOURCE_DIR = join(__dirname, 'src');
const ROOT_DIR = join(__dirname, '../..');
const WASI_THREADS_TARGET = 'wasm32-wasip1-threads';
const WASI_BINARY_NAME = 'rolldown-binding.wasm32-wasi';
const EMSCRIPTEN_TARGET = 'wasm32-unknown-emscripten';

const napiCli = new NapiCli();
const buildCommand = createBuildCommand(process.argv.slice(2));

const argsOptions = buildCommand.getOptions();
configureWasiRustc(argsOptions.target);
// The Emscripten binding is linked for web pages and workers (`@rolldown/workerd`), into its own
// directory, so its generated `binding.cjs` does not replace the native one.
const outputDir = argsOptions.target === EMSCRIPTEN_TARGET ? './src/emscripten-web' : './src';
const emscriptenStdOptions = configureEmscriptenStd(argsOptions);
const emscriptenPatchOptions = configureEmscriptenPatches(argsOptions);

const napiArgs = {
  ...argsOptions,
  cargoOptions: [...emscriptenStdOptions, ...emscriptenPatchOptions],
  outputDir,
  manifestPath: '../../crates/rolldown_binding/Cargo.toml',
  platform: true,
  package: 'rolldown_binding',
  jsBinding: 'binding.cjs',
  dts: 'binding.d.cts',
  // The napi-rs cache key covers build inputs (target, profile, features,
  // flags, cargo config, dependency graph) but never the Rust source, so the
  // cache can retain declarations after the Rust binding metadata changes.
  // WASI and emscripten builds must regenerate their exact declaration surface.
  dtsCache:
    argsOptions.target === WASI_THREADS_TARGET || argsOptions.target === EMSCRIPTEN_TARGET
      ? false
      : argsOptions.dtsCache,
  constEnum: false,
};

console.info('args:', napiArgs);

try {
  const { task } = await napiCli.build(napiArgs);
  await task;
  if (argsOptions.target === WASI_THREADS_TARGET) {
    validateWasiReactorArtifacts();
  }
} catch (error) {
  // remove previous build artifacts
  console.error(error);
  for (const file of globSync(`${outputDir}/rolldown-binding.*.{node,wasm}`, {
    absolute: true,
    cwd: __dirname,
  })) {
    rmSync(file, { force: true, recursive: true });
  }
  process.exitCode = 1;
}

// Rust's prebuilt std for this target is built with another Emscripten version, whose ABI can
// differ, so build std with the installed emsdk, as the target's documentation asks.
// `RUSTC_BOOTSTRAP` allows the unstable `build-std` on the pinned stable toolchain.
function configureEmscriptenStd(options: {
  target?: string;
  profile?: string;
  release?: boolean;
}): string[] {
  if (options.target !== EMSCRIPTEN_TARGET) return [];
  process.env.RUSTC_BOOTSTRAP ??= '1';
  process.env.CARGO_UNSTABLE_BUILD_STD ??= 'std,panic_abort';
  // At the opt-level of the prebuilt std: `release-wasi`'s "s" made builds 2-4% slower.
  const profile = options.profile ?? (options.release ? 'release' : 'dev');
  return ['std', 'core', 'alloc'].flatMap((name) => [
    '--config',
    `profile.${profile}.package.${name}.opt-level=3`,
  ]);
}

// `.cargo/emscripten.toml` patches crates that are not released yet, for this target only. They are
// resolved into a lock file of this build, made from `Cargo.lock`, so the build does not change
// `Cargo.lock`. A patch is not used while the lock file has a newer version of its crate, so the
// patched crates are updated: Cargo then picks the patch.
function configureEmscriptenPatches(options: { target?: string }): string[] {
  if (options.target !== EMSCRIPTEN_TARGET) return [];
  const config = join(ROOT_DIR, '.cargo/emscripten.toml');
  const targetDir = resolve(process.env.CARGO_TARGET_DIR ?? join(ROOT_DIR, 'target'));
  const lockfile = join(targetDir, EMSCRIPTEN_TARGET, 'Cargo.lock');
  mkdirSync(dirname(lockfile), { recursive: true });
  copyFileSync(join(ROOT_DIR, 'Cargo.lock'), lockfile);
  const cargoOptions = [
    '--config',
    `resolver.lockfile-path=${JSON.stringify(lockfile)}`,
    '--config',
    config,
  ];
  const patched = Array.from(
    readFileSync(config, 'utf8').matchAll(/^([\w-]+) = \{ git = /gm),
    ([, name]) => name,
  );
  execFileSync('cargo', ['update', ...cargoOptions, ...patched], {
    cwd: ROOT_DIR,
    stdio: 'inherit',
  });
  return cargoOptions;
}

function configureWasiRustc(target: unknown): void {
  if (target !== WASI_THREADS_TARGET) return;

  // RUSTC must be the real toolchain binary, not the rustup shim, so the wasi
  // link step can locate crt1-reactor.o.
  const rustcPath = resolveRustcPath();
  if (!existsSync(rustcPath)) {
    throw new Error(`Could not resolve the real rustc executable at ${rustcPath}`);
  }
  process.env.RUSTC = rustcPath;
}

function resolveRustcPath(): string {
  try {
    return execFileSync('rustup', ['which', 'rustc'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
  } catch {
    const rustcCommand = process.env.RUSTC || 'rustc';
    const sysroot = execFileSync(rustcCommand, ['--print', 'sysroot'], {
      encoding: 'utf8',
    }).trim();
    return join(sysroot, 'bin', process.platform === 'win32' ? 'rustc.exe' : 'rustc');
  }
}

function validateWasiReactorArtifacts(): void {
  const releaseArtifact = join(SOURCE_DIR, `${WASI_BINARY_NAME}.wasm`);
  if (!existsSync(releaseArtifact)) {
    throw new Error(`WASI build did not produce ${releaseArtifact}`);
  }

  const debugArtifact = join(SOURCE_DIR, `${WASI_BINARY_NAME}.debug.wasm`);
  for (const artifact of [releaseArtifact, debugArtifact]) {
    if (!existsSync(artifact)) continue;
    const module = new WebAssembly.Module(new Uint8Array(readFileSync(artifact)));
    const exports = WebAssembly.Module.exports(module);
    const hasInitialize = exports.some(
      ({ name, kind }) => name === '_initialize' && kind === 'function',
    );
    const hasStart = exports.some(({ name }) => name === '_start');
    if (!hasInitialize || hasStart) {
      throw new Error(
        `WASI reactor invariant failed for ${artifact}: expected a function export named "_initialize" and no "_start" export`,
      );
    }
  }
}
