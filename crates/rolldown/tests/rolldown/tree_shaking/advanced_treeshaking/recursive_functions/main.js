function visit(node) {
  if (!node) return;
  visit(node.k0);
  visit(node.k1);
  visit(node.k2);
  visit(node.k3);
  visit(node.k4);
  visit(node.k5);
  visit(node.k6);
  visit(node.k7);
  node.visited = true;
}
const tree = { k0: { k1: null }, k2: null, visited: false, unused: 'DEAD_tree' };
visit(tree);

function sum(node) {
  if (!node) return 0;
  return (
    node.value +
    sum(node.k0) +
    sum(node.k1) +
    sum(node.k2) +
    sum(node.k3) +
    sum(node.k4) +
    sum(node.k5) +
    sum(node.k6) +
    sum(node.k7) +
    sum(node.k8) +
    sum(node.k9)
  );
}
const numbers = { value: 1, k0: { value: 2 }, unused: 'DEAD_numbers' };

function last(node) {
  return node.next ? last(node.next) : node;
}
const list = { next: { next: null, value: 0 }, value: 0, unused: 'DEAD_list' };
last(list).value = 1;

export const done = tree.visited && sum(numbers) === 3 && list.next.value === 1;
