var foo = { x: true };
var { bar = foo } = {};
bar.x = false;

var foo2 = { x: true };
var [bar2 = foo2] = [];
bar2.x = false;

var foo3 = { x: true };
function param({ bar3 = foo3 }) {
  bar3.x = false;
}
param({});

var foo4 = { x: true };
function paramDefault(bar4 = foo4) {
  bar4.x = false;
}
paramDefault();

export const results = [
  foo.x ? 'stale' : 'written',
  foo2.x ? 'stale' : 'written',
  foo3.x ? 'stale' : 'written',
  foo4.x ? 'stale' : 'written',
];
