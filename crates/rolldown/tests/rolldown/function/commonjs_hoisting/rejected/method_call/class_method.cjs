class Setup {
  run() {
    exports.read = function () {
      return typeof this;
    };
  }
}
new Setup().run();
