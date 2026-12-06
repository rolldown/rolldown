globalThis.__initLog.push('startup-begin');
await new Promise((resolve) => setImmediate(resolve));
globalThis.__initLog.push('startup-end');
export const started = 1;
