import call from './call.cjs';
import optionalCall from './optional_call.cjs';
import * as optionalTag from './optional_tag.cjs';
import staticBlock from './static_block.cjs';
import classMethod from './class_method.cjs';

console.log(
  JSON.stringify([
    call.read(),
    (optionalCall?.read)(),
    (optionalTag?.read)`x`,
    staticBlock.read(),
    classMethod.read(),
  ]),
);
