Object.defineProperty(exports, 'bad', {
  enumerable: true,
  get() {
    throw new Error('getter-boom');
  },
});
