globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import obj from './object.js';
import array from './array.js';
import fn from './fn.js';
import decl from './decl.js';
import C from './class.js';
import getter from './getter.js';
import primitive from './primitive.js';
import alias from './alias.js';
import { config } from './barrel.js';
import noop from './noop.js';
import Empty from './empty.js';
import strings from './strings.js';

export function main() {
  if (obj.flag) log('DEAD_object');
  if (array[0]) log('DEAD_array');
  if (fn()) log('DEAD_function');
  if (decl()) log('DEAD_declaration');
  if (C.flag) log('DEAD_class');
  if (getter.flag) log('DEAD_getter');
  if (primitive) log('DEAD_primitive');
  if (alias.flag) log('DEAD_alias');
  if (config.flag) log('DEAD_reexport');
  obj.value;
  noop('DEAD_call');
  new Empty('DEAD_new');
  strings.map((x) => +x);
  return 1;
}
