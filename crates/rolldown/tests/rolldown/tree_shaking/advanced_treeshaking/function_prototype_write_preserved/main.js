globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

// A statement after the write calls `make`, and `new` runs the setter of the new prototype.
function make() {
  return new Late();
}
function Late() {
  this.value = 1;
}
Late.prototype = {
  set value(v) {
    log('LIVE_late_setter');
  },
};
make();

// Included code reads a getter of the new prototype.
function Used() {}
Used.prototype = {
  get kind() {
    return 'LIVE_kind';
  },
};
log(new Used().kind);

// A write through a binding of the function. With two writes, the DCE of the scan stage keeps the
// binding.
function Aliased() {}
const alias = Aliased;
alias.prototype = {
  get kind() {
    return 'LIVE_alias_kind';
  },
};
alias.label = 'alias';
log(new Aliased().kind);

// A read of `prototype` through the function sees the write through the binding. The read does
// not give the prototype to unknown code, so only the holder rule keeps the write.
function Read() {}
const readAlias = Read;
readAlias.prototype = { kind: 'LIVE_prototype_read' };
readAlias.label = 'read';
log(Read.prototype.kind);

// Each module adds a property `prototype` to `Function.prototype`. A module that throws cannot
// remove it, so this code removes it after the import.
const rejects = (promise) =>
  promise.then(
    () => false,
    (error) => error instanceof TypeError,
  );
export const inherited = (async () => {
  await import('./inherited-setter.js');
  const arrow = await rejects(import('./readonly-arrow.js'));
  delete Function.prototype.prototype;
  const asyncFn = await rejects(import('./readonly-async.js'));
  delete Function.prototype.prototype;
  return [arrow, asyncFn];
})();
