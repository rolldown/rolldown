var a = { x: true };
var f = a;
var b = { x: true };
var f = b;
f.x = false;

function local() {
  var c = { x: true };
  var g = { x: 1 };
  var g = c;
  g.x = false;
  if (c.x) return 'stale';
  return 'written';
}

function param(h) {
  var d = { x: true };
  var h = d;
  h.x = false;
  if (d.x) return 'stale';
  return 'written';
}

export const results = [b.x ? 'stale' : 'written', local(), param({ x: 1 })];
