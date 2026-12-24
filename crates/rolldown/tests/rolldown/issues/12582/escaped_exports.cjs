function clear(_, obj) {
  delete obj.url;
}
exports.url = 'initial';
clear(0, exports);
