'use strict';
exports.a = () => import('./target.cjs').then((m) => m.v);
