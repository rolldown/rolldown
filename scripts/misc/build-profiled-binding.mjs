/**
 * Usage: node scripts/misc/build-profiled-binding.mjs <new-output-directory> <trainer> [args...]
 * The trainer receives the instrumented binding path as its final argument.
 */
import { execFileSync } from 'node:child_process';
import * as fs from 'node:fs';
import { tmpdir } from 'node:os';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const [directory, trainer, ...args] = process.argv.slice(2);

if (!directory || !trainer) {
  throw new Error('Provide a new output directory and a training command');
}

function run(cmd, cmdArgs, options = {}) {
  return execFileSync(cmd, cmdArgs, {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'inherit'],
    ...options,
  });
}

const target = /^host: (\S+)/m.exec(run('rustc', ['-vV']))?.[1];
const targets = {
  'aarch64-apple-darwin': 'darwin-arm64',
  'x86_64-apple-darwin': 'darwin-x64',
  'aarch64-unknown-linux-gnu': 'linux-arm64-gnu',
  'x86_64-unknown-linux-gnu': 'linux-x64-gnu',
  'aarch64-unknown-linux-musl': 'linux-arm64-musl',
  'x86_64-unknown-linux-musl': 'linux-x64-musl',
  'aarch64-pc-windows-msvc': 'win32-arm64-msvc',
  'x86_64-pc-windows-msvc': 'win32-x64-msvc',
};
const platform = targets[target];

if (!platform || !platform.startsWith(`${process.platform}-${process.arch}`)) {
  throw new Error(
    `The native Node and Rust targets must match: ${process.platform}-${process.arch}, ${target}`,
  );
}

const filename = `rolldown-binding.${platform}.node`;
const source = path.join(root, 'packages/rolldown/src', filename);
const apple = process.platform === 'darwin';
const suffix = process.platform === 'win32' ? '.exe' : '';
const splitDebug = ['darwin-arm64', 'linux-x64-gnu', 'win32-x64-msvc'].includes(platform);
const sysroot = run('rustc', ['--print', 'sysroot']).trim();
const tools = path.join(sysroot, 'lib/rustlib', target, 'bin');
const profdata = path.join(tools, 'llvm-profdata' + suffix);
const lld = platform === 'darwin-arm64' ? path.join(tools, 'gcc-ld/ld64.lld') : undefined;

if (!fs.existsSync(profdata)) {
  throw new Error('Install llvm-tools-preview for the repository toolchain');
}

if (lld && !fs.existsSync(lld)) {
  throw new Error(`Missing LLVM linker in the Rust toolchain: ${lld}`);
}

const bindings = fs.readdirSync(path.dirname(source));

if (bindings.some((name) => /^rolldown-binding\..+\.(node|wasm)$/.test(name))) {
  throw new Error('Use a clean checkout without prebuilt bindings in packages/rolldown/src');
}

const output = path.resolve(directory);
fs.mkdirSync(output);
const work = fs.realpathSync(fs.mkdtempSync(path.join(tmpdir(), 'rolldown-pgo-')));
const wrapper = path.join(work, 'rustc-wrapper' + suffix);
const raw = path.join(work, 'raw');
const profile = path.join(work, 'merged.profdata');

function pnpm(params, env) {
  // On Windows pnpm is a command file. Only pass fixed build arguments and validated targets
  if (process.platform === 'win32') {
    run('cmd.exe', ['/d', '/c', 'pnpm', ...params], { env, stdio: 'inherit' });
  } else {
    run('pnpm', params, { env, stdio: 'inherit' });
  }
}

function build(stage, profileFlag) {
  const env = { ...process.env };
  const optimized = stage === 'optimized';
  const flags = [
    profileFlag,
    '-Cllvm-args=-pgso-lwss-only=false',
    '-Cllvm-args=-inline-threshold=25',
  ];

  for (const key of Object.keys(env)) {
    if (key.startsWith('CARGO_PROFILE_RELEASE_')) delete env[key];
  }

  delete env.RUSTFLAGS;
  delete env.CARGO_ENCODED_RUSTFLAGS;
  delete env.CARGO_BUILD_RUSTFLAGS;
  delete env[`CARGO_TARGET_${target.toUpperCase().replaceAll('-', '_')}_RUSTFLAGS`];
  delete env.RUSTC_WORKSPACE_WRAPPER;
  delete env.LLVM_PROFILE_FILE;

  if (splitDebug) {
    env.CARGO_PROFILE_RELEASE_DEBUG = 'line-tables-only';
    env.CARGO_PROFILE_RELEASE_STRIP = 'none';

    if (apple) env.CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO = 'packed';
  }

  if (optimized && lld) {
    flags.push(
      `-Clink-arg=-fuse-ld=${lld}`,
      '-Clink-arg=-Wl,--bp-compression-sort=both,--icf=safe',
    );
  } else if (apple) {
    flags.push('-Clink-arg=-Wl,-deduplicate');
  }

  if (target.startsWith('aarch64-')) {
    flags.push(
      `-Cllvm-args=-profile-summary-cutoff-cold=${optimized ? '999000' : '990000'}`,
      `-Cllvm-args=-enable-machine-outliner=${optimized ? 'conservative-pgo' : 'always'}`,
    );
  }

  env.TARGET_CC = 'clang';
  env.RUSTC_WRAPPER = wrapper;
  env.PGO_RUSTFLAGS = flags.join('\x1f');
  env.CARGO_TARGET_DIR = path.join(work, stage);

  const params = ['run', 'ci:build-release-binding', '--target', target];

  if (target.endsWith('-linux-gnu')) params.push('--use-napi-cross');

  pnpm(params, env);
}

try {
  run('rustc', ['scripts/misc/pgo_rustc.rs', '-o', wrapper]);
  fs.mkdirSync(raw);
  const instrumented = path.join(work, 'instrumented.node');
  build('instrumented', `-Cprofile-generate=${raw}`);

  try {
    fs.copyFileSync(source, instrumented);

    if (apple && splitDebug) run('strip', ['-x', '-S', instrumented]);

    pnpm(['--filter', 'rolldown', 'run', 'build-node'], process.env);
  } finally {
    fs.unlinkSync(source);
  }

  const env = { ...process.env };
  delete env.NAPI_RS_FORCE_WASI;
  delete env.NAPI_RS_WASI_FLAVOR;
  env.NAPI_RS_NATIVE_LIBRARY_PATH = instrumented;
  env.LLVM_PROFILE_FILE = path.join(raw, '%m-%p.profraw');
  run(trainer, [...args, instrumented], { env, stdio: 'inherit' });
  run(profdata, ['merge', '--failure-mode=any', '-o', profile, raw]);

  if (!/Maximum function count:\s*[1-9]/.test(run(profdata, ['show', profile]))) {
    throw new Error('Training produced no execution counts');
  }

  build('optimized', `-Cprofile-use=${profile}`);

  if (splitDebug) {
    const targetDir = path.join(work, 'optimized');

    if (apple) {
      const dsym = path.join(targetDir, target, 'release/librolldown_binding.dylib.dSYM');
      const uuid = (file) =>
        /^UUID: ([0-9A-Fa-f-]{36}) \(arm64\)/m.exec(run('dwarfdump', ['--uuid', file]))?.[1];
      const id = uuid(source);

      if (!id || id !== uuid(dsym)) throw new Error('Mismatched debug symbols');
    }

    run(process.execPath, [
      'scripts/misc/split-debuginfo.mjs',
      '--target',
      target,
      '--target-dir',
      targetDir,
      '--out-dir',
      output,
    ]);
  }

  fs.copyFileSync(profile, path.join(output, 'merged.profdata'));
  fs.copyFileSync(source, path.join(output, filename));
} finally {
  fs.rmSync(work, { recursive: true, force: true });
}
