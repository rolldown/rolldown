const a = { p: 1 };
delete a?.p;
const b = { c: { d: 1 } };
delete b?.c.d;
const k = 'p';
const e = { p: 1 };
delete e?.[k];
const g = { p: 1 };
delete g?.p;
const h = { p: 1 };
delete h.p;

export const results = [
  a.p ? 'kept' : 'gone',
  b.c.d ? 'kept' : 'gone',
  e.p ? 'kept' : 'gone',
  g.p ? 'kept' : 'gone',
  h.p ? 'kept' : 'gone',
];
