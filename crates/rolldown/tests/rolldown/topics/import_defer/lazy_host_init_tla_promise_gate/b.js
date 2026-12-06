globalThis.__initLog.push('b-start');
if (globalThis.__useGate) {
  await new Promise((resolve) => {
    globalThis.__finishB = resolve;
  });
} else {
  await Promise.resolve();
}
globalThis.__initLog.push('b-end');
export const b = 1;
