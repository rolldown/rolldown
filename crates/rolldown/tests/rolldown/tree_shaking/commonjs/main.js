import assert from 'node:assert';

import * as ns from './src/basic_ns/';
import default_cjs from './src/basic_ref_with_named_default';
import service from './src/service.cjs';
import alias from './src/alias.cjs';
import settings from './src/settings.cjs';
import * as agents from './src/agent.cjs';
import { Derived } from './src/heritage.cjs';
import { Computed } from './src/computed.cjs';
import reassigned from './src/reassigned.cjs';
import { Server, warn, create, f } from './src/server.cjs';
import * as export_star_from_cjs from './src/export_star_from_cjs/';
import { another as another1 } from './src/nested_export_star_from_cjs/';

import { a } from './src/named_import_export_star_from_cjs/';

import react from './src/indirect_common_js/';

assert.equal(ns.a, 'basic-a');
assert.equal(ns.tag, Symbol.for('tag'));
assert.equal(ns.read(), 42);
assert.equal(new ns.Component(42).props, 42);
assert.equal(default_cjs.a, 'basic-ref-with-named-default-a');
assert.equal(default_cjs.read(), 42);
assert.equal(new default_cjs.Box(42).value, 42);
assert.equal(service.getConfig().port, 3000);
assert.equal(service.version, 2);
assert.equal(alias.getPort()(), 8080);
settings.setPort(443);
assert.equal(settings.port, 443);
assert.ok(new agents.Agent() instanceof agents.Agent);
assert.equal(new agents.Direct().get(), 1);
assert.equal(new agents.Local().get(), 2);
assert.equal(agents.LIMIT, 10);
assert.ok(new Derived() instanceof Derived);
assert.equal(new Computed().get(), 3);
assert.equal(reassigned.Foo(), 7);
assert.equal(new Server(1234).getPort(), 1234);
assert.equal(warn('x'), 'w:x');
assert.equal(create().get(), 1);
assert.equal(f(), 2);

assert.equal(export_star_from_cjs.a, 'export-star-from-cjs-a');

assert.equal(a, 'named-import-export-star-from-cjs-a');

assert.equal(another1.a, 'nested-export-star-from-cjs-a');

assert.equal(react.a, 'react-like-a');
