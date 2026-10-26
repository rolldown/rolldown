class Setup {
  static {
    exports.read = function () {
      return typeof this;
    };
  }
}
