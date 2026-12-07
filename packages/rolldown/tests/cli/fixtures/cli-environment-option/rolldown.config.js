import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { setTimeout } from 'node:timers/promises';
import { defineConfig, rolldown } from 'rolldown';

export default defineConfig(async () => {
  // Check that environment variables are set correctly
  assert.strictEqual(process.env.PRODUCTION, 'true');
  assert.strictEqual(process.env.FOO, 'bar');
  assert.strictEqual(process.env.HOST, 'http://localhost:4000');
  // The binding reads `ROLLDOWN_RUNTIME` once at load, so `--environment` must
  // apply first. Only threaded WASI lets it select CurrentThread; native ignores
  // it and stays MultiThread. The report comes from the binding the CLI loaded.
  const { target, flavor } = Object.values(createRequire(import.meta.url).cache)
    .find((entry) => typeof entry?.exports?.getRuntimeCapabilities === 'function')
    .exports.getRuntimeCapabilities();
  if (target === 'native') assert.strictEqual(flavor, 'MultiThread');
  if (target === 'wasi-threads') assert.strictEqual(flavor, 'CurrentThread');
  if (process.env.ASSERT_ROLLDOWN_WORKER_THREADS) {
    // The worker pool starts on the first async binding call.
    const bundle = await rolldown({
      input: 'entry',
      plugins: [
        {
          name: 'virtual',
          resolveId: (id) => (id === 'entry' ? id : null),
          load: (id) => (id === 'entry' ? 'export default 1' : null),
        },
      ],
    });
    await bundle.generate();
    await bundle.close();
    // Let newly created threads finish setting their names before inspecting /proc.
    await setTimeout(100);
    const workers = readdirSync('/proc/self/task').filter((tid) => {
      try {
        // Linux keeps 15 bytes of a thread name: 'rolldown-runtime-N' reads as 'rolldown-runtim'.
        return readFileSync(`/proc/self/task/${tid}/comm`, 'utf8').trim() === 'rolldown-runtim';
      } catch (error) {
        // Other threads can exit between listing tasks and reading their names.
        if (error.code === 'ENOENT') return false;
        throw error;
      }
    });
    assert.strictEqual(workers.length, 2);
  }
  return {
    input: './index.js',
  };
});
