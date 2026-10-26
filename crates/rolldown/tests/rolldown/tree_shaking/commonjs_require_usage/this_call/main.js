import assert from 'node:assert';

// A call through the exports object passes the exports object as `this`.
const arrow = require('./arrow.js');
assert.strictEqual(arrow.method(), 'arrow');

const functionWithoutThis = require('./function_without_this.js');
assert.strictEqual(functionWithoutThis.method(), 'function-without-this');

const functionWithThis = require('./function_with_this.js');
assert.strictEqual(functionWithThis.method(), 'function-with-this-other');

const aliasWithoutThis = require('./alias_without_this.js');
assert.strictEqual(aliasWithoutThis.method(), 'alias-without-this');

const aliasWithThis = require('./alias_with_this.js');
assert.strictEqual(aliasWithThis.method(), 'alias-with-this-other');

assert.strictEqual(require('./direct_call.js').method(), 'direct-call-other');

const hasOwnProperty = require('./has_own_property.js');
assert.strictEqual(hasOwnProperty.keep, 'has-own-property-keep');
assert.strictEqual(hasOwnProperty.hasOwnProperty('other'), true);

const writtenTwice = require('./written_twice.js');
assert.strictEqual(writtenTwice.method(), 'written-twice-other');

// An arrow function reads the `this` of the module scope, which is the exports object.
const { method: lexicalThisMethod } = require('./lexical_this.js');
assert.strictEqual(lexicalThisMethod(), 'lexical-this-other');
