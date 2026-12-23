import lib from './direct.cjs';
import forwarded from './forward.cjs';
import passed from './passed.cjs';
lib.hook = function () {
  this.n++;
  return this._cfg;
};
forwarded.added = function () {
  this.n++;
  return this._cfg;
};
function install(obj) {
  obj.hook = function () {
    this.n++;
  };
}
install(passed);
