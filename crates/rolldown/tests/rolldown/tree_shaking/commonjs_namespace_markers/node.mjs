import { forwardedFromJs, forwardedNsFromJs, nonNode } from './barrel.js';
import reexportBabelNode, * as reexportBabelNodeNs from './reexport_babel.cjs';
import reexportOuterNode, * as reexportOuterNodeNs from './reexport_node.cjs';
export { default as lib } from './node.cjs';
export * as ns from './namespace.cjs';

export function readValue() {
  return nonNode.default.value;
}

export function readForwardedFromJs() {
  return [forwardedFromJs.x, forwardedNsFromJs.default.x];
}

export function readForwardedInNode() {
  return [
    reexportBabelNode.value,
    reexportBabelNodeNs.default.value,
    reexportOuterNode.value,
    reexportOuterNodeNs.default.value,
  ];
}
