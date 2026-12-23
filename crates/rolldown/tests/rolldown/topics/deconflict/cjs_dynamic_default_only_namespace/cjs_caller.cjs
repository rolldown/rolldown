let Symbol = { toStringTag: 'cjs-local' };
module.exports = {
  getDynamic: () => import('./hello.js'),
  getSymbol: () => Symbol,
  setSymbol(nextSymbol) {
    Symbol = nextSymbol;
  },
};
