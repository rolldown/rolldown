import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { readdirSync } from 'node:fs';
import { setTimeout } from 'node:timers/promises';
import { Worker } from 'node:worker_threads';

// This thread never loads rolldown, so each worker's exit tears down the last
// environment that loaded the addon.
const rounds = [];
for (const mode of ['exit', 'terminate', 'exit', 'terminate', 'exit']) {
  const worker = new Worker(new URL('./runtime-restart-worker.mjs', import.meta.url), {
    workerData: { mode },
  });
  const exited = once(worker, 'exit');
  const [{ built }] = await once(worker, 'message');
  const threadsAlive = countThreads();
  worker.postMessage('counted');
  if (mode === 'terminate') {
    await once(worker, 'message');
    await worker.terminate();
  }
  const [exitCode] = await exited;
  const threadsAfterExit = await settledThreadCount(threadsAlive);
  rounds.push({ mode, built, exitCode, threadsAlive, threadsAfterExit });
}
console.log(JSON.stringify(rounds));

// A thread that was just joined can stay listed for a moment.
async function settledThreadCount(threadsAlive) {
  const expected = threadsAlive - Number(process.env.ROLLDOWN_WORKER_THREADS);
  const deadline = Date.now() + 2000;
  let count = countThreads();
  while (count !== null && count > expected && Date.now() < deadline) {
    await setTimeout(10);
    count = countThreads();
  }
  return count;
}

function countThreads() {
  if (process.platform === 'linux') {
    return readdirSync('/proc/self/task').length;
  }
  if (process.platform === 'darwin') {
    // A header line, then one line per thread.
    const lines = execFileSync('ps', ['-M', '-p', String(process.pid)], { encoding: 'utf8' });
    return lines.trim().split('\n').length - 1;
  }
  return null;
}
