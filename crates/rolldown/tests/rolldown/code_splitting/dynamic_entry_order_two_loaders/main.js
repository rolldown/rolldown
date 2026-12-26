const z1 = await import('./z1.js');
const z2 = await z1.loadZ2();
const a = await z2.loadA();
if (!(z1.v1 + z2.v2 + a.X() === 'h1h2h1h2')) throw new Error('bad');
