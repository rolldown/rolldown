import lib from './direct.cjs';
import forwarded from './forward.cjs';
lib.hook = function () {
  this.n++;
  return this._cfg;
};
forwarded.added = function () {
  this.n++;
  return this._cfg;
};
