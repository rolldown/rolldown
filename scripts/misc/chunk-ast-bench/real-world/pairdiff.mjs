// node pairdiff.mjs FILE_A FILE_B : print first normalized difference with context
import fs from 'node:fs';
import { minifySync } from '/home/user/rd-main/packages/rolldown/dist/utils-index.mjs';
const n = (f) => {
  const r = minifySync(
    f,
    fs
      .readFileSync(f, 'utf8')
      .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, 'UUID')
      .replace(/(?<=["'`/])([A-Za-z0-9_$.-]+?)[.-][A-Za-z0-9_-]{8}\.(js|css)/g, '$1.HASH.$2'),
    {
      compress: false,
      mangle: false,
      codegen: { removeWhitespace: true },
      comments: false,
      sourcemap: false,
    },
  );
  if (r.errors?.length) console.log('ERR', f, JSON.stringify(r.errors[0]).slice(0, 300));
  return r.code;
};
const [a, b] = [n(process.argv[2]), n(process.argv[3])];
let i = 0;
while (i < a.length && a[i] === b[i]) i++;
console.log('len', a.length, b.length, 'first diff at', i);
console.log('A:', a.slice(Math.max(0, i - 150), i + 150));
console.log('B:', b.slice(Math.max(0, i - 150), i + 150));
