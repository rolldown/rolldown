import db from './multi_escape_via.cjs';

function clear(obj) {
  delete obj.url;
}
clear(db);
