export const names = { first: 'Ada', last: 'unused-foreign' };
export const messages = { hello: () => 'hello', bye: () => 'unused-method' };
export const receiver = {
  read() {
    return this.value;
  },
  value: 'from-this',
};
export const changed = { read: () => 'original', value: 'from-replacement' };
