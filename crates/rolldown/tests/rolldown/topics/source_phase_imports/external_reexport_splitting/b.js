import source otherName from 'wasm-pkg/add.wasm';
export function checkShadow(addModule) {
  return [addModule, otherName];
}
export { otherName as addSource };
