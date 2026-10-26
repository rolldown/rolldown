import assert from 'node:assert';
import { method as regexKeyMethod } from './regex_key.js';
import { method as lexicalMethod } from './lexical.js';
import { method as helperMethod } from './helper.js';
import { keep } from './escape.js';

// An arrow function reads the `this` of the module scope, which is the exports object.
assert.strictEqual(lexicalMethod(), 'lexical-other');

// `this && this.__importDefault` reads no export.
assert.strictEqual(helperMethod(), 'helper-method');

// Other code can read any export through `this`.
assert.strictEqual(keep, 'escape-keep');
assert.strictEqual(globalThis.thisEscape.other, 'escape-other');

// A read with a regex key can read any export.
assert.strictEqual(regexKeyMethod(), 'regex-key-read');
