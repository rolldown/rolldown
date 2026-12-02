import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// `SourceMap.toString` returns the JSON from Rust while the map is unchanged. That is only right
// when Rust escapes strings exactly as `JSON.stringify` does.
let content = '';
for (let code = 0; code < 0x3000; code++) {
  if (code < 0xd800 || code > 0xdfff) content += String.fromCharCode(code);
}
content += '😀\ufeff\uffff';

export default defineTest({
  config: {
    input: 'entry',
    plugins: [
      {
        name: 'test',
        resolveId(id) {
          if (id === 'entry') return '/entry"\\\u0001é.js';
        },
        load(id) {
          if (id === '/entry"\\\u0001é.js') {
            return {
              code: 'console.log(1);\n',
              map: {
                version: 3,
                sources: ['a\u0001"\\é\u2028\u007f.js'],
                sourcesContent: [content],
                names: ['x\u007f\u0000'],
                mappings: 'AAAA',
              },
            };
          }
        },
      },
    ],
    output: {
      sourcemap: true,
    },
  },
  afterTest(output) {
    const map = output.output[0].map!;
    expect(map.sourcesContent![0]).toBe(content);
    expect(map.toString()).toBe(JSON.stringify(map));
  },
});
