import assert from 'node:assert';

import * as ns from './src/basic_ns/';
import default_cjs from './src/basic_ref_with_named_default';
import service from './src/service.cjs';
import alias from './src/alias.cjs';
import settings from './src/settings.cjs';
import dynamic from './src/dynamic.cjs';
import writer from './src/dynamic-write.cjs';
import escape from './src/escape.cjs';
import replacement from './src/replace.cjs';
import installed from './src/install.cjs';
import computed from './src/computed-call.cjs';
import * as agents from './src/agent.cjs';
import { Derived } from './src/heritage.cjs';
import { Computed } from './src/computed.cjs';
import reassigned from './src/reassigned.cjs';
import { Server, warn, create, f, read } from './src/server.cjs';
import * as export_star_from_cjs from './src/export_star_from_cjs/';
import { another as another1 } from './src/nested_export_star_from_cjs/';

import { a } from './src/named_import_export_star_from_cjs/';

import react from './src/indirect_common_js/';
import { value, config } from './src/dead-calls.js';
import * as barrel from './src/named-barrel.js';
import { log } from './src/logger.cjs';
import { receiver, get } from './src/receiver.cjs';
import hooks from './src/hooks.cjs';
import captured from './src/captured-hook.cjs';
import field from './src/field-hook.cjs';
import versioned from './src/top-level-this.cjs';
import accessor from './src/accessor.cjs';
import codec from './src/chained.cjs';
import helper, { wrap } from './src/ts-helper.cjs';

assert.equal(ns.a, 'basic-a');
assert.equal(ns.tag, Symbol.for('tag'));
assert.equal(ns.read(), 42);
assert.equal(new ns.Component(42).props, 42);
assert.equal(default_cjs.a, 'basic-ref-with-named-default-a');
assert.equal(default_cjs.read(), 42);
assert.equal(new default_cjs.Box(42).value, 42);
assert.equal(service.read(), 3000);
assert.equal(service.version, 2);
service.getConfig = () => ({ port: 8080 });
assert.equal(service.read(), 8080);
assert.equal(service.LIMIT, 10);
assert.equal(alias.getPort()(), 8080);
settings.setPort(443);
assert.equal(settings.port, 443);
assert.equal(settings.LIMIT, 20);
assert.equal(dynamic.pick('port'), 3000);
assert.equal(dynamic.LIMIT, 30);
writer.set('port', 443);
assert.equal(writer.port, 443);
escape.self().version++;
assert.equal(escape.version, 2);
replacement.install(function () {
  this.version += this.step;
});
replacement.update();
assert.equal(replacement.version, 2);
installed.install();
installed.update();
assert.equal(installed.version, 2);
computed.install();
const key = ['update'].pop();
computed[key]();
assert.equal(computed.version, 2);
assert.ok(new agents.Agent() instanceof agents.Agent);
assert.equal(new agents.Direct().get(), 1);
assert.equal(new agents.Local().get(), 2);
assert.equal(agents.LIMIT, 10);
assert.ok(new Derived() instanceof Derived);
assert.equal(new Computed().get(), 3);
assert.equal(reassigned.Foo(), 7);
assert.equal(new Server(1234).getPort(), 1234);
assert.equal(read.call(config), 8080);
assert.equal(get.call(receiver), 23);
assert.equal(barrel.get(), 42);
barrel.setLogger(function () {
  return this;
});
assert.equal(log(), undefined);
assert.equal(warn('x'), 'w:x');
assert.equal(create().get(), 1);
assert.equal(f(), 2);

assert.equal(export_star_from_cjs.a, 'export-star-from-cjs-a');

assert.equal(a, 'named-import-export-star-from-cjs-a');

assert.equal(another1.a, 'nested-export-star-from-cjs-a');

assert.equal(react.a, 'react-like-a');
assert.equal(value, 10);

hooks.hook = function () {
  this.version++;
  return this._cfg;
};
assert.equal(hooks.run().port, 3000);
assert.equal(hooks.version, 2);
captured.install = function () {
  captured.hook = () => this.version++;
};
captured.install();
captured.run();
assert.equal(captured.version, 2);

class Base {
  constructor() {
    return field;
  }
}
class Sub extends Base {
  install = (field.hook = () => {
    this.version++;
    return this.secret;
  });
}
new Sub();
assert.equal(field.run(), 42);
assert.equal(field.version, 2);

assert.equal(versioned.version, 2);
assert.equal(versioned.read(), 2);
assert.equal(versioned.LIMIT, 10);
assert.equal(accessor.read(), 42);
assert.equal(codec.parse(), 'ok');
assert.equal(wrap('ok').default, 'ok');
assert.equal(helper.LIMIT, 12);
