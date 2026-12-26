import assert from 'node:assert';
import { modules } from './dist/main';

assert.deepStrictEqual(Object.keys(modules), ['./modules/user-admin/a.js', './modules/user/a.js']);
