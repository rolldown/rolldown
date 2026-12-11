const add_default = import.source('./add.wasm');
module.exports = {
  loadFromCjs() {
    return add_default;
  },
};
