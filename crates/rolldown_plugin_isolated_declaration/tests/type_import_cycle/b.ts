import type { A } from './a.ts';

export function makeB(a: A): B {
  return { a };
}

export type B = { a: A };
