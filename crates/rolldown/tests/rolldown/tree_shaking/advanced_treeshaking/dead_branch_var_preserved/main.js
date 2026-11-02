globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

let mode = 'off';
function set_mode(value) {
  mode = value;
}

// A read and a write after the `if`. Without the declaration, the read and the write throw in
// strict mode.
function readAfter() {
  if (mode === 'on') {
    var value = 'NEVER_read';
    set_mode('NEVER');
  }
  return value;
}
log(`LIVE_read_${readAfter()}`);
function writeAfter() {
  if (mode === 'on') {
    var written;
  }
  written = 'LIVE_write';
  return written;
}
log(writeAfter());

// A live alternate, and a test with an effect.
function withAlternate() {
  if (mode === 'on') {
    var both = 'NEVER_both';
  } else {
    let both2 = 'LIVE_alternate';
    log(both2);
  }
  return both;
}
log(`LIVE_alternate_${withAlternate()}`);
function on() {
  log('LIVE_test_effect');
  return true;
}
function keepTest() {
  if (on()) {
    log('LIVE_consequent');
  } else {
    var alternate = 'NEVER_alternate';
    set_mode('NEVER');
  }
  return alternate;
}
log(`LIVE_keep_test_${keepTest()}`);

// An `else if` chain with a `var` in each dead branch, and a `for` loop in a dead branch.
function chain() {
  if (mode === 'on') {
    var first = 'NEVER_first';
  } else if (mode === 'off') {
    log('LIVE_chain');
  } else {
    var last = 'NEVER_last';
  }
  return `${first}_${last}`;
}
log(`LIVE_chain_${chain()}`);
function loop() {
  if (mode === 'on') {
    for (var i = 0; i < 3; i++) set_mode('NEVER');
  }
  return i;
}
log(`LIVE_loop_${loop()}`);

// A parameter and a catch parameter of the same name.
function parameter(a) {
  if (mode === 'on') {
    var a = 'NEVER_parameter';
  }
  return a;
}
log(parameter('LIVE_parameter'));
function catchParameter() {
  try {
    throw new Error('caught');
  } catch (e) {
    if (mode === 'on') {
      var e = 'NEVER_catch';
    }
  }
  return e;
}
log(`LIVE_catch_${catchParameter()}`);

// A hoisted function after a `return` reads a `var` that a removed statement declares.
function afterReturn() {
  return read();
  var late = 'NEVER_late';
  function read() {
    return late;
  }
}
log(`LIVE_after_return_${afterReturn()}`);

// A `var` of the module scope.
if (mode === 'on') {
  var topLevel = 'NEVER_top';
}
log(`LIVE_top_${topLevel}`);

export const done = true;
