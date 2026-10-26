// `exports.__proto__ = …` sets the prototype of the exports object, so a name without an own
// export can still have a value. This getter also reads another export through `this`.
exports.__proto__ = {
  get inherited() {
    return this.other;
  },
};
exports.other = 'proto-require-other';
exports.unread = 'proto-require-unread';
