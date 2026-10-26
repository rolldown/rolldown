globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import * as ns from './lib.js';

function visit(node) {
  if (!node) return;
  visit(node.left);
  visit(node.right);
  node.visited = true;
}
const leaf = { left: null, right: null, visited: false };
visit({ left: { left: null, right: leaf, visited: false }, right: null, visited: false });
if (leaf.visited) log('LIVE_visit');

function f(x) {
  if (!x) return;
  x.seen = true;
  g(x.a);
}
function g(y) {
  if (!y) return;
  f(y.b);
}
const deep = { seen: false, a: null };
f({ seen: false, a: { b: { seen: false, a: { b: deep } } } });
if (deep.seen) log('LIVE_mutual');

function walk(node, depth) {
  return depth ? walk(node, depth - 1).next : node;
}
const end = { value: 0 };
walk({ next: { next: end, value: 0 }, value: 0 }, 2).value = 1;
if (end.value) log('LIVE_returns');

function visitAll(node) {
  node.value = 1;
  for (const child of node.children) visitAll(child);
}
const grandchild = { value: 0, children: [] };
visitAll({ value: 0, children: [{ value: 0, children: [grandchild] }] });
if (grandchild.value) log('LIVE_children');

function down(node, depth) {
  if (depth === 0) {
    node.value = 1;
    return;
  }
  down(node.inner, depth - 1);
}
down({ inner: ns }, 2);
if (ns.inner.value) log('LIVE_namespace');

function sum(node) {
  if (!node) return 0;
  return node.value + sum(node.k0) + sum(node.k1) + sum(node.k2) + sum(node.k3);
}
const getterLeaf = {
  get value() {
    log('LIVE_deep_getter');
    return 1;
  },
};
sum({ value: 0, k0: { value: 0, k1: { value: 0, k2: { value: 0, k3: getterLeaf } } } });

const a = {
  get x() {
    return b;
  },
};
const b = { y: a, z: 0 };
a.x.y.x.z = 1;
if (b.z) log('LIVE_getter_cycle');

class A {
  static get next() {
    return B;
  }
}
class B {
  static back = A;
  static value = 0;
}
A.next.back.next.value = 1;
if (B.value) log('LIVE_class_cycle');

function resize(list, grow) {
  if (!grow) list.reverse();
  else list.length = 3;
}
const items = ['a', 'a'];
for (const grow of [false, true]) resize(items, grow);
items.find((item) => {
  if (!item) log('LIVE_hole');
  return false;
});

function setLength(list) {
  list.length = 3;
  return true;
}
setLength(['b', 'b']);
const grown = ['a', 'a'];
const other = ['a'];
(setLength(grown) ? other : other)[0] = 'a';
grown.find((item) => {
  if (!item) log('LIVE_replay');
  return false;
});

export const done = true;
