import assert from 'node:assert';
import { read } from './with_eval.js';
import { inherited as importedInherited } from './proto_import.js';

assert.strictEqual(read(), 'evaluated-unread');
// An entry keeps every export, because the exports are its public interface.
assert.strictEqual(require('./entry_target.js').keep, 'entry-target-keep');

// A `__proto__` write keeps every export, through `import` and through `require()`.
assert.strictEqual(importedInherited, 'proto-import-other');
assert.strictEqual(require('./proto_require.js').inherited, 'proto-require-other');

// A write with a regex key keeps every export.
assert.strictEqual(require('./regex_write.js')['/a/gi'], 'regex-write-read');
