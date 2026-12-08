// Handling of the Vite checkout (`vite/` at the repo root, gitignored), the
// single Vite checkout shared by the dev-server test harness
// (`packages/test-dev-server`, see `main.ts`) and Vite's own test suite
// (`packages/vite-tests/run.ts`, which clones this checkout locally). It is
// a plain clone of vitejs/vite on the `rolldown-canary` branch rebased onto
// the latest `main`, so both harnesses track the canary line instead of a
// pinned commit.

import { execFileSync, execSync } from 'node:child_process';
import nodeFs from 'node:fs';
import nodePath from 'node:path';
import nodeUrl from 'node:url';

// scripts/src/setup-vite/checkout.ts sits three levels below the repo root.
export const repoRoot = nodePath.resolve(
  nodePath.dirname(nodeUrl.fileURLToPath(import.meta.url)),
  '../../..',
);
export const viteDir = nodePath.join(repoRoot, 'vite');

export const run = (cmd: string, cwd: string): void => {
  console.log(`[setup-vite] ${cmd}`);
  execSync(cmd, { cwd, stdio: 'inherit' });
};

// Spawn a Node script directly, without a shell: run() goes through the
// platform shell, which on Windows is cmd.exe (execSync uses %ComSpec%) and
// cannot execute POSIX-style paths such as `./node_modules/.bin/rolldown`.
export const runNode = (scriptPath: string, args: string[], cwd: string): void => {
  console.log(`[setup-vite] node ${[scriptPath, ...args].join(' ')}`);
  execFileSync(process.execPath, [scriptPath, ...args], { cwd, stdio: 'inherit' });
};
const capture = (cmd: string, cwd: string): string =>
  execSync(cmd, { cwd, encoding: 'utf8' }).trim();

// The Vite branch with the rolldown-side patches, and the Vite branch it is
// rebased onto. A `vX.Y` maintenance branch sets them to `rolldown-canary-A.B`
// and `vA.B`, where `A.B` is a Vite minor that ships rolldown X.Y. Until Vite
// has a `vA.B` branch, `viteBranch` is used as-is. See MAINTENANCE.md.
// The pull-based HMR delivery changes the `dev()` API that Vite calls, so this
// uses the branch of https://github.com/vitejs/vite/pull/24213 until that
// change is in `rolldown-canary`.
const viteBranch = 'hmr-pull-core';
const viteBase = 'main';

// Ensure `vite/` has a checkout at the latest `viteBranch` rebased onto the
// latest `viteBase`, so canary-side fixes take effect right away and the
// newest Vite changes surface incompatibilities early.
//
//   - Missing (fresh clone / CI): clone `viteBranch` and rebase it.
//   - Clean and on `viteBranch`: update to the latest upstream state
//     (kept as-is when the fetch fails, e.g. offline).
//   - Dirty or not on `viteBranch`: taken over by the developer, used
//     exactly as-is so local experiments are never trampled.
export function ensureViteCheckout(): void {
  if (!nodeFs.existsSync(nodePath.join(viteDir, 'package.json'))) {
    run(`git clone --branch ${viteBranch} https://github.com/vitejs/vite.git vite`, repoRoot);
    rebaseOntoViteBase();
  } else {
    updateViteCheckout();
  }
  const head = capture('git rev-parse --short HEAD', viteDir);
  console.log(`[setup-vite] using vite ${head}`);
}

function updateViteCheckout(): void {
  const dirty = capture('git status --porcelain', viteDir) !== '';
  if (dirty || capture('git rev-parse --abbrev-ref HEAD', viteDir) !== viteBranch) {
    console.log(
      `[setup-vite] vite/ ${dirty ? 'has local changes' : `is not on ${viteBranch}`}, using it as-is`,
    );
    return;
  }
  try {
    run('git fetch origin', viteDir);
  } catch {
    console.log('[setup-vite] fetch failed, using the existing checkout as-is');
    return;
  }
  run(`git checkout -B ${viteBranch} origin/${viteBranch}`, viteDir);
  rebaseOntoViteBase();
}

function rebaseOntoViteBase(): void {
  try {
    capture(`git rev-parse --verify --quiet refs/remotes/origin/${viteBase}`, viteDir);
  } catch {
    console.log(`[setup-vite] vite has no ${viteBase} branch yet, using ${viteBranch} as-is`);
    return;
  }
  run(`git rebase origin/${viteBase}`, viteDir);
}
