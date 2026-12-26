For example, this warning happens with the following config:

```js [rolldown.config.js]
export default {
  input: 'main.js',
  plugins: [
    {
      name: 'emit-data',
      buildStart() {
        // On a case-insensitive file system, the second file overwrites the first
        this.emitFile({ type: 'asset', fileName: 'Data.txt', source: 'a' });
        this.emitFile({ type: 'asset', fileName: 'data.txt', source: 'b' });
      },
    },
  ],
};
```
