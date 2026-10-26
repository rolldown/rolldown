import assert from 'node:assert';

// One entry holds a tracked and an untracked module.
const t = require('./tracked.js');
const o = require('./untracked.js');
assert.strictEqual(t.keep, 'tracked-keep');
assert.strictEqual(o.keep, 'untracked-keep');
globalThis.sink = o;

function send(value) {
  return Object.keys(value);
}
const sent = require('./send.js');
assert.deepStrictEqual(send(sent), ['keep', 'unread']);

const computedKey = require('./computed_key.js');
const key = ['un', 'read'].join('');
assert.strictEqual(computedKey[key], 'computed-key-unread');

const inOperator = require('./in_operator.js');
assert.ok('unread' in inOperator);

const { keep: restKeep, ...rest } = require('./object_rest.js');
assert.strictEqual(restKeep, 'object-rest-keep');
assert.strictEqual(rest.unread, 'object-rest-unread');

let reassignedLet = require('./reassigned_let.js');
assert.strictEqual(reassignedLet.keep, 'reassigned-let-keep');
reassignedLet = null;

const writeThrough = require('./write_through.js');
writeThrough.keep = 'write-through-changed';
assert.strictEqual(require('./write_through.js').keep, 'write-through-changed');

const deleteThrough = require('./delete_through.js');
delete deleteThrough.keep;

// The scanner visits this read before the declaration, so it cannot count it.
function readBeforeDeclaration() {
  return readEarly.keep;
}
const readEarly = require('./read_before_declaration.js');
assert.strictEqual(readBeforeDeclaration(), 'read-before-declaration-keep');

export const exportedBinding = require('./exported_binding.js');

const typeofRead = require('./typeof_read.js');
assert.strictEqual(typeof typeofRead, 'object');

let assignedLater;
assignedLater = require('./assigned_later.js');
assert.strictEqual(assignedLater.keep, 'assigned-later-keep');

const logical = require('./logical.js') || {};
assert.strictEqual(logical.keep, 'logical-keep');

const spread = { ...require('./spread.js') };
assert.strictEqual(spread.unread, 'spread-unread');

const forIn = require('./for_in.js');
const forInNames = [];
for (const name in forIn) forInNames.push(name);
assert.deepStrictEqual(forInNames, ['keep', 'unread']);

// JavaScript gives the key `1e21` the name `'1e+21'`, and the key `1e-7` the name `'1e-7'`.
const { 1e21: numericBig, 1e-7: numericSmall } = require('./numeric_key.js');
assert.strictEqual(numericBig, 'numeric-key-big');
assert.strictEqual(numericSmall, 'numeric-key-small');

// The key `/a/ig` is the string `'/a/gi'`, which is not the source text of the regex.
const regexKey = require('./regex_key.js');
// oxfmt-ignore
assert.strictEqual(regexKey[/a/ig], 'regex-key-read');
