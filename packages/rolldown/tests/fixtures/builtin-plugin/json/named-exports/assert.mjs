// @ts-nocheck
import assert from 'node:assert';
import { attributed, json, name } from './dist/main';

assert(name === '@test-fixture/named-exports');
assert(name === json.name);
assert(json.const === true);
assert.deepStrictEqual(Object.keys(attributed), ['default']);
assert.deepStrictEqual(attributed.default, json);
