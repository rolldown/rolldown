import assert from 'node:assert';
import * as ns from './dep.js';

// A plain `__proto__:` key in the namespace object would set its prototype
// instead of adding the export, so check it is an own property after the update too.
assert.ok(Object.hasOwn(ns, '__proto__'), 'ns should have an own `__proto__` export');
assert.match(ns.__proto__, /^v[01]$/);

import.meta.hot.accept();
