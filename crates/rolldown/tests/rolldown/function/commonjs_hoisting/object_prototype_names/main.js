import read from './read.cjs';
import moduleRead from './module_read.cjs';
import orAssign from './or_assign.cjs';
import nestedWrite from './nested_write.cjs';
import { toString, valueOf } from './own_write.cjs';

console.log(
  read.before,
  typeof moduleRead.before,
  orAssign.constructor.name,
  typeof nestedWrite.hasOwnProperty,
  toString(),
  valueOf(),
);
