import assert from 'node:assert';

const constMember = require('./const_member.js');
assert.strictEqual(constMember.keep, 'const-member-keep');

assert.strictEqual(require('./direct_member.js').keep, 'direct-member-keep');

const { keep: destructureKeep } = require('./destructure.js');
assert.strictEqual(destructureKeep, 'destructure-keep');

let letMember = require('./let_member.js');
assert.strictEqual(letMember.keep, 'let-member-keep');

var varMember = require('./var_member.js');
assert.strictEqual(varMember.keep, 'var-member-keep');

const stringKey = require('./string_key.js');
assert.strictEqual(stringKey['keep'], 'string-key-keep');

function readNestedScope() {
  const nestedScope = require('./nested_scope.js');
  return nestedScope.keep;
}
assert.strictEqual(readNestedScope(), 'nested-scope-keep');

const optionalChain = require('./optional_chain.js');
assert.strictEqual(optionalChain?.keep, 'optional-chain-keep');

const esModuleFlagMember = require('./es_module_flag_member.js');
assert.strictEqual(esModuleFlagMember.keep, 'es-module-flag-member-keep');
assert.strictEqual(esModuleFlagMember.__esModule, true);

assert.strictEqual(require('./es_module_flag_direct.js').keep, 'es-module-flag-direct-keep');

const { keep: esModuleFlagDestructureKeep } = require('./es_module_flag_destructure.js');
assert.strictEqual(esModuleFlagDestructureKeep, 'es-module-flag-destructure-keep');

require('./unused.js');
assert.strictEqual(globalThis.unusedEvaluated, true);
