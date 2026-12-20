import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { isWasiTest, testsDir } from 'rolldown-tests/utils';
import { describe, expect, test } from 'vitest';

// Native Tokio workers have Linux thread names; WASI uses a different runtime.
describe.skipIf(process.platform !== 'linux' || isWasiTest)('native runtime workers', () => {
  function countWorkers(env: NodeJS.ProcessEnv = {}, cpu?: string): number {
    const script = `
      import { readdirSync, readFileSync } from 'node:fs';
      import { setTimeout } from 'node:timers/promises';
      await import('rolldown');
      // Let newly created threads finish setting their names before inspecting /proc.
      await setTimeout(100);
      const workers = readdirSync('/proc/self/task').filter(tid => {
        try {
          return readFileSync('/proc/self/task/' + tid + '/comm', 'utf8').trim() === 'rolldown-worker';
        } catch (error) {
          // Other threads can exit between listing tasks and reading their names.
          if (error.code === 'ENOENT') return false;
          throw error;
        }
      });
      console.log(workers.length);
    `;
    const args = ['--input-type=module', '--eval', script];
    const output = execFileSync(
      cpu === undefined ? process.execPath : 'taskset',
      cpu === undefined ? args : ['--cpu-list', cpu, process.execPath, ...args],
      {
        cwd: testsDir(),
        encoding: 'utf8',
        timeout: 10_000,
        env: {
          ...process.env,
          ROLLDOWN_WORKER_THREADS: undefined,
          TOKIO_WORKER_THREADS: undefined,
          ...env,
        },
      },
    );
    return Number(output.trim());
  }

  test('uses the standard Tokio override', () => {
    expect(countWorkers({ TOKIO_WORKER_THREADS: '2' })).toBe(2);
  });

  test('prefers the Rolldown override', () => {
    expect(countWorkers({ ROLLDOWN_WORKER_THREADS: '3', TOKIO_WORKER_THREADS: '2' })).toBe(3);
  });

  test.each(['0', 'invalid'])('ignores invalid Rolldown override %s', (value) => {
    expect(countWorkers({ ROLLDOWN_WORKER_THREADS: value, TOKIO_WORKER_THREADS: '2' })).toBe(2);
  });

  test('uses CPU affinity when choosing the default', () => {
    // Select a CPU the parent can use; CI containers need not have CPU 0 available.
    const allowed = readFileSync('/proc/self/status', 'utf8').match(/^Cpus_allowed_list:\s*(\d+)/m);
    expect(allowed).not.toBeNull();
    expect(countWorkers({}, allowed![1])).toBe(1);
    // Explicit overrides remain authoritative even when the process has only one CPU.
    expect(countWorkers({ ROLLDOWN_WORKER_THREADS: '3' }, allowed![1])).toBe(3);
  });
});

// Parsing runs on Tokio workers and minifying on the Rayon pool. Nested arrays are not folded away,
// so both see the full depth.
test.skipIf(isWasiTest)('native threads do not overflow on deeply nested code', () => {
  const script = `
    import { rolldown } from 'rolldown';
    const code = 'export default (x) => ' + '['.repeat(1250) + 'x' + ']'.repeat(1250);
    const build = await rolldown({
      input: 'entry',
      plugins: [{ name: 'deep', resolveId: (id) => id, load: () => code }],
    });
    await build.generate({ minify: true });
  `;
  const child = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
    cwd: testsDir(),
    encoding: 'utf8',
    timeout: 10_000,
    env: { ...process.env, RUST_MIN_STACK: undefined },
  });
  expect(child.signal).toBeNull();
  expect(child.status, child.stderr).toBe(0);
});
