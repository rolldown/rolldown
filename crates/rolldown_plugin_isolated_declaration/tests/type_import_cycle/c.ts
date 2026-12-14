import type { C } from './c.ts';

export type C = { next: C | null };
export const c: C = { next: null };
