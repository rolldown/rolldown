import assert from 'node:assert/strict';
import withObject, * as withObjectNs from './with_object.cjs';
import withObjectModule, * as withObjectModuleNs from './with_object_module.cjs';

withObject.connect(42);
assert.equal(withObject.url, 42);
assert.equal(withObjectNs.default.url, 42);

withObjectModule.connect(43);
assert.equal(withObjectModule.url, 43);
assert.equal(withObjectModuleNs.default.url, 43);
