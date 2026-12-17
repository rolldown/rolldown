// m-w.js loads first and enters the p.js/q.js cycle at p.js, so q.js runs first.
const { W } = await import('./m-w.js');
const { load } = await import('./z.js');
const { A } = await load();
if (!(W === 'Pq' && A === 1)) throw new Error('bad ' + W);
