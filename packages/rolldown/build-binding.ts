import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { createBuildCommand, NapiCli } from '@napi-rs/cli';
import { globSync } from 'glob';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SOURCE_DIR = join(__dirname, 'src');
const WASI_THREADS_TARGET = 'wasm32-wasip1-threads';
const WASI_BINARY_NAME = 'rolldown-binding.wasm32-wasi';
const EMSCRIPTEN_TARGET = 'wasm32-unknown-emscripten';
// `@rolldown/workerd` runs the Emscripten binding in workerd and web pages, which
// have no Node.js file system: link it for those environments, into its own directory.
const EMSCRIPTEN_WEB_FLAG = '--emscripten-web';

const emscriptenWeb = process.argv.includes(EMSCRIPTEN_WEB_FLAG);
const args = process.argv.slice(2).filter((arg) => arg !== EMSCRIPTEN_WEB_FLAG);

const napiCli = new NapiCli();
const buildCommand = createBuildCommand(args);

const argsOptions = buildCommand.getOptions();
configureWasiRustc(argsOptions.target);
if (emscriptenWeb && argsOptions.target !== EMSCRIPTEN_TARGET) {
  throw new Error(`${EMSCRIPTEN_WEB_FLAG} needs --target ${EMSCRIPTEN_TARGET}`);
}
const outputDir = emscriptenWeb ? './src/emscripten-web' : './src';
const emscriptenStdOptions = configureEmscriptenStd(argsOptions);

const napiArgs = {
  ...argsOptions,
  cargoOptions: emscriptenStdOptions,
  outputDir,
  configPath: emscriptenWeb ? writeEmscriptenWebConfig() : argsOptions.configPath,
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

// The package config with the Emscripten environment set to web pages and workers. A
// separate config replaces the package.json one, so it is a full copy.
function writeEmscriptenWebConfig(): string {
  const { napi } = JSON.parse(readFileSync(join(__dirname, 'package.json'), 'utf8'));
  napi.wasm.emscripten = { ...napi.wasm.emscripten, environment: 'web,worker' };
  const file = join(mkdtempSync(join(tmpdir(), 'rolldown-napi-')), 'napi.json');
  writeFileSync(file, JSON.stringify(napi));
  return file;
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
