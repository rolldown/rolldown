import('./lib.js').then(({ foo: x, thing: a }) => []);

import('./lib2.js');

const a = await import('./lib3.js');

import('./shell.js');
