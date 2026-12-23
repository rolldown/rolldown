// w.js loads first and enters the p.js/q.js cycle at p.js, so q.js runs first.
await import('./w.js');
const { later } = await import('./z.js');
const a = await later();
if (!(a.A === 'Pq')) throw new Error('bad ' + a.A);
