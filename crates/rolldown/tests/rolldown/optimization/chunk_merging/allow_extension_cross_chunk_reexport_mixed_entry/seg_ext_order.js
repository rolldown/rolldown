(globalThis.__extOrder ??= []).push('seg');
export const own = 'own';
export * from 'ext_star';
if (!globalThis.__extOrder.includes('ext')) throw new Error('seg ran before ext');
