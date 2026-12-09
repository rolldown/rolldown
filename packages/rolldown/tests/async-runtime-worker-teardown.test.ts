import { spawnSync } from 'node:child_process';
import nodePath from 'node:path';
import { fileURLToPath } from 'node:url';

import { isWasiTest } from '@tests/runtime-flavor';
import { expect, test } from 'vitest';

const testsDir = fileURLToPath(new URL('.', import.meta.url));
const loaderCancellationChildPath = nodePath.join(
  testsDir,
  'fixtures',
  'async-runtime-worker-teardown',
  'loader-cancellation-child.mjs',
);
const runtimeRestartChildPath = nodePath.join(
  testsDir,
  'fixtures',
  'async-runtime-worker-teardown',
  'runtime-restart-child.mjs',
);
const runtimeWorkers = 4;

test.skipIf(isWasiTest)(
  'terminating a worker with a pending loader task does not panic or poison the main realm',
  { timeout: 30_000 },
  () => {
    const child = spawnSync(process.execPath, [loaderCancellationChildPath], {
      cwd: testsDir,
      encoding: 'utf8',
      env: {
        ...process.env,
        RUST_BACKTRACE: '0',
      },
      timeout: 25_000,
    });

    expect(child.error).toBeUndefined();
    expect(child.signal).toBeNull();
    expect(child.status, child.stderr || child.stdout).toBe(0);
    expect(child.stderr).not.toContain('Rolldown panicked');
    const result = JSON.parse(child.stdout.trim().split('\n').at(-1)!);
    expect(result).toMatchObject({
      mainBundleGenerations: 2,
      replacementBundleGenerations: 1,
      workerExternalSideEffectsEntered: true,
      workerNormalLoadEntered: true,
    });
  },
);

// napi-rs shuts the runtime down when the last environment that loaded the addon
// goes away and starts it again on the next load (worker pools, Electron reloads).
test.skipIf(isWasiTest)(
  'the runtime stops with the last worker that loaded rolldown and starts again on the next load',
  { timeout: 30_000 },
  () => {
    const child = spawnSync(process.execPath, [runtimeRestartChildPath], {
      cwd: testsDir,
      encoding: 'utf8',
      env: {
        ...process.env,
        ROLLDOWN_WORKER_THREADS: String(runtimeWorkers),
        RUST_BACKTRACE: '0',
      },
      timeout: 25_000,
    });

    expect(child.error).toBeUndefined();
    expect(child.signal).toBeNull();
    expect(child.status, child.stderr || child.stdout).toBe(0);
    expect(child.stderr).not.toContain('Rolldown panicked');
    const rounds: {
      mode: string;
      built: boolean;
      exitCode: number;
      threadsAlive: number;
      threadsAfterExit: number;
    }[] = JSON.parse(child.stdout.trim().split('\n').at(-1)!);
    expect(rounds.map(({ mode, built, exitCode }) => ({ mode, built, exitCode }))).toEqual([
      { mode: 'exit', built: true, exitCode: 0 },
      { mode: 'terminate', built: true, exitCode: 1 },
      { mode: 'exit', built: true, exitCode: 0 },
      { mode: 'terminate', built: true, exitCode: 1 },
      { mode: 'exit', built: true, exitCode: 0 },
    ]);

    // The child counts threads only on Linux and macOS.
    if (process.platform !== 'linux' && process.platform !== 'darwin') return;
    // Each exit joins the runtime threads and the next load starts them again.
    const stopped = rounds.map((round) => round.threadsAlive - round.threadsAfterExit);
    const restarted = rounds
      .slice(1)
      .map((round, index) => round.threadsAlive - rounds[index].threadsAfterExit);
    for (const threads of [...stopped, ...restarted]) {
      expect(threads, JSON.stringify(rounds)).toBeGreaterThanOrEqual(runtimeWorkers);
    }
  },
);
