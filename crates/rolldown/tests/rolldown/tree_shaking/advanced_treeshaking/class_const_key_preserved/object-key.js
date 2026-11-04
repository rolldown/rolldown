// `toString` of the key reads `lateKey` before its declaration. A fold of the read would remove
// the throw.
const objectKey = {
  toString() {
    if (lateKey.flag) return 'never';
    return 'key';
  },
};
class ObjectKey {
  [objectKey]() {}
}
const lateKey = { flag: false };
export { ObjectKey };
