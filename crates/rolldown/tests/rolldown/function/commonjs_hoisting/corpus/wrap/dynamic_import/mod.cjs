'use strict';
module.exports = { a: () => import('./target.cjs').then((m) => m.v) };
