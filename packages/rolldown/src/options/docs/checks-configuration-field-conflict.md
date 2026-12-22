::: code-group

```js [rolldown.config.js]
export default {
  tsconfig: './tsconfig.json',
  transform: {
    jsx: 'react',
  },
};
```

```json [tsconfig.json]
{
  "compilerOptions": {
    "jsx": "preserve"
  }
}
```

:::
