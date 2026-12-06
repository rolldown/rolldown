globalThis.__initLog.push('t1:before');
await Promise.resolve();
globalThis.__initLog.push('t1:after');
export const t1 = 't1';
