globalThis.__log ??= [];
export const value = globalThis.__ready ?? 'unset';
globalThis.__log.push(`impl:${value}`);
