globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

// Unknown code calls a method, so its parameters are unknown.
class Params {
  check(flag) {
    if (flag) log('LIVE_param');
  }
}
new Params().check(true);

// Unknown code reads what a method returns.
class Returns {
  make() {
    return { a: 1, b: 2 };
  }
}
log(`LIVE_keys_${Object.keys(new Returns().make()).join('_')}`);

// A write in a method and in a constructor that run.
let enabled = false;
function set_enabled(value) {
  enabled = value;
}
class Enabler {
  enable() {
    set_enabled(true);
  }
}
new Enabler().enable();
if (enabled) log('LIVE_method_write');
let created = false;
class Creator {
  constructor() {
    created = true;
  }
}
new Creator();
if (created) log('LIVE_constructor_write');

// A field that a method reads through `this`, a `super` call, and `arguments`.
class Base {
  name() {
    return 'LIVE_super';
  }
}
class Child extends Base {
  label = 'LIVE_this';
  read() {
    return this.label;
  }
  name() {
    return super.name();
  }
  count() {
    return `LIVE_arguments_${arguments.length}`;
  }
}
const child = new Child();
log(child.read());
log(child.name());
log(child.count(1, 2));

// A method that runs before the initialization of the binding that it reads.
class Early {
  read() {
    if (late) log('LIVE_late');
  }
}
try {
  new Early().read();
} catch {
  log('LIVE_tdz');
}
let late = true;
function set_late(value) {
  late = value;
}
new Early().read();

export const done = true;
